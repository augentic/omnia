//! End-to-end tests for `omnia:vcs`: every scenario runs a guest component
//! from `crates/test-programs` through the omnia runtime over a recording
//! backend. The guest asserts what crosses the boundary and traps on
//! failure; the host asserts the place every location resolved to and the
//! calls the backend saw, in order, so a call the host refused itself is
//! one the backend never saw.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, MetadataExt as _};
use futures::FutureExt as _;
use omnia::{Connect, ExitStatus, Grants, GuestEntry, ManifestSource, Mount, NoOptions};
use omnia_test::host::{Backends, Deployment, Run, precompiled, scratch};
use omnia_wasi_mounts::WasiMounts;
use omnia_wasi_otel::{OtelDefault, WasiOtel};
use omnia_wasi_vcs::{
    Change, ChangeKind, CloneOptions, Conflict, Entry, Error, FutureResult, LogEntry, Merged,
    Place, Precondition, Rule, VcsClient, WasiVcs,
};
use parking_lot::Mutex;

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_vcs!();

// The wiring a production `runtime!` generates, over the scenario backend.
mod wired {
    use super::{OtelDefault, Recorder, WasiOtel, WasiVcs};

    omnia::runtime!({
        mode: command,
        hosts: {
            WasiVcs: Recorder,
            WasiOtel: OtelDefault,
        },
    });
}

// ------------------------------------------------------------------------
// Harness
// ------------------------------------------------------------------------

// `deployment` over `recorder`, with the guest's streams and the host's logs captured
async fn run(recorder: &Recorder, deployment: Deployment) -> Run {
    let backends = Backends::defaults().await.vcs(recorder.clone());
    let captured = deployment.captured();
    let run = captured
        .run_host::<WasiVcs, _>(backends)
        .await
        .unwrap_or_else(|error| panic!("guest runs: {error:#}\n{}", captured.stderr()));
    assert_eq!(run.status, ExitStatus::SUCCESS, "the guest failed: {}", run.stderr);
    run
}

// ------------------------------------------------------------------------
// Scenario backend
// ------------------------------------------------------------------------

// The entries in the long log and the long status, one more than a page
// holds.
const LONG: usize = 1001;

// Records every call with the host path its place resolved to, and the
// grants and mounts each `clone_repo`, `fetch`, and `push` carried. It
// locates each local address a call would dial, as a backend does: a
// `clone_repo` `url` with no `://`, and the address its script records for
// a remote. It answers from a fixed script keyed on the place's last
// segment and on the names a call carries:
//
// - `head` at `plain` is no repository, and at `unborn` finds no commit;
// - `init` at `existing`, and `add` and `clone_repo` at `taken`, find the
//   place held, naming it;
// - `pending` at `dirty` is three changes and at `big` is `LONG`, both out
//   of path order, and elsewhere is none;
// - a log of `long-<n>` runs from `n` to the end of a `LONG`-commit chain,
//   and any other log is two commits;
// - `resolve`, `labelled`, and `fetched` of `missing` find nothing, and
//   `fetched` from the remote `unknown` names that remote;
// - a merge of `conflicting` comes back in conflict, out of path order;
// - `push` to `moved` diverges;
// - `descends` from `unrelated` is false, and from a fault's name fails
//   with that fault;
// - the bookmarks under `guarded/` are a table, checking each precondition
//   as `label` moves one, and under `unchecked/` the same table where a
//   `label` with a precondition is `unsupported`.
//
// It keeps the `private` directory, if any, from every guest.
#[derive(Clone, Debug, Default)]
struct Recorder {
    calls: Arc<Mutex<Vec<String>>>,
    grants: Arc<Mutex<Vec<Grants>>>,
    mounts: Arc<Mutex<Vec<String>>>,
    remotes: Arc<BTreeMap<String, PathBuf>>,
    bookmarks: Arc<Mutex<BTreeMap<String, String>>>,
    private: Option<PathBuf>,
    lent_location: bool,
}

// what the generated `main` would connect; a suite hands in its own
impl Connect for Recorder {
    type ConnectOptions = NoOptions;

    fn connect_with(_: NoOptions) -> impl Future<Output = anyhow::Result<Self>> {
        std::future::ready(Ok(Self::default()))
    }
}

// the bookmarks the backend keeps a table of, absent until `label` sets them
fn tracked(name: &str) -> bool {
    name.starts_with("guarded/") || name.starts_with("unchecked/")
}

fn expected(when: Option<&Precondition>) -> String {
    match when {
        None => "none".to_owned(),
        Some(Precondition::Absent) => "absent".to_owned(),
        Some(Precondition::Matches(commit)) => format!("matches:{commit}"),
    }
}

impl Recorder {
    fn keeping(private: impl Into<PathBuf>) -> Self {
        Self {
            private: Some(private.into()),
            ..Self::default()
        }
    }

    fn with_remotes<'a>(remotes: impl IntoIterator<Item = (&'a str, PathBuf)>) -> Self {
        let remotes = remotes.into_iter().map(|(name, address)| (name.to_owned(), address));
        Self {
            remotes: Arc::new(remotes.collect()),
            ..Self::default()
        }
    }

    fn record(&self, call: String) {
        self.calls.lock().push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }

    fn record_dial(&self, grants: &Grants, place: &Place) {
        self.grants.lock().push(grants.clone());
        for mount in place.mounts().entries() {
            let (entry, subpath) = place
                .mounts()
                .beneath(&mount.host_path, |entry| entry.name == mount.name)
                .expect("resolving a backend mount")
                .expect("the backend's list reaches its own mount");
            assert!(subpath.as_os_str().is_empty());
            assert!(Arc::ptr_eq(&entry.dir, &mount.dir));
            assert_eq!(entry.writable(), mount.writable());
        }
        let names: Vec<&str> =
            place.mounts().entries().iter().map(|mount| mount.name.as_str()).collect();
        self.mounts.lock().push(names.join(" "));
    }

    fn grants(&self) -> Vec<Grants> {
        self.grants.lock().clone()
    }

    fn mounts(&self) -> Vec<String> {
        self.mounts.lock().clone()
    }

    fn locate(&self, at: &Place, address: &Path, write: bool) -> Result<(), Error> {
        let place = at.locate(address, write)?;
        self.record(format!("located {}", held(&place)));
        Ok(())
    }

    fn locate_remote(&self, repo: &Place, remote: &str, write: bool) -> Result<(), Error> {
        self.remotes.get(remote).map_or(Ok(()), |address| self.locate(repo, address, write))
    }
}

fn mount(name: &str, path: &Path, writable: bool) -> Mount {
    Mount {
        name: name.to_owned(),
        path: path.to_path_buf(),
        writable,
    }
}

// `path` spelled relative to the current directory
fn from_current(path: &Path) -> PathBuf {
    let current = std::env::current_dir().and_then(fs::canonicalize).expect("current directory");
    let path = fs::canonicalize(path).expect("resolving the path");
    let common = current
        .ancestors()
        .find(|ancestor| path.starts_with(ancestor))
        .expect("the paths share a root");
    let up = current.strip_prefix(common).expect("an ancestor").components().map(|_| "..");
    up.collect::<PathBuf>().join(path.strip_prefix(common).expect("an ancestor"))
}

// a guest whose grants hold no mount, compiled once for every boot here
fn guest() -> GuestEntry {
    let source = precompiled(test_programs::VCS_READ_ONLY).expect("the guest precompiles");
    GuestEntry::new("guest", source).command().grants(Grants::none().interfaces(["*"]))
}

// `deployment` with `guest` booted over `recorder` and shut down, running nothing
async fn boot(recorder: &Recorder, deployment: Deployment) -> anyhow::Result<()> {
    let backends = Backends::defaults().await.vcs(recorder.clone());
    let runtime = deployment
        .entry(guest())
        .boot(backends, |deployment| {
            deployment.host::<WasiVcs>()?.host::<WasiOtel>()?;
            Ok(())
        })
        .await?;
    runtime.shutdown();
    Ok(())
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

// The place's path is informational; the handle it holds must be the very
// directory that path names, so a backend working through it works there.
fn held(place: &Place) -> String {
    let by_handle = place.dir().dir_metadata().expect("place handle metadata");
    let by_path = Dir::open_ambient_dir(place.path(), ambient_authority())
        .and_then(|dir| dir.dir_metadata())
        .expect("place path opens");
    assert_eq!(
        (by_handle.dev(), by_handle.ino()),
        (by_path.dev(), by_path.ino()),
        "place handle is the directory at `{}`",
        place.path().display()
    );
    shown(place.path())
}

fn named(place: &Place) -> String {
    place.path().file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

// Every variant of the seam's `Error`, and an untyped failure with context.
fn fault(name: &str) -> Option<anyhow::Error> {
    let error = match name {
        "not-a-repository" => Error::NotARepository,
        "exists" => Error::Exists("held".to_owned()),
        "not-found" => Error::NotFound("not-found".to_owned()),
        "pending" => Error::Pending(vec!["a.rs".to_owned(), "b.rs".to_owned()]),
        "denied" => Error::Denied("refused".to_owned()),
        "invalid" => Error::Invalid("past the cap".to_owned()),
        "unsupported" => Error::Unsupported("no remotes".to_owned()),
        "access" => Error::Access("refused".to_owned()),
        "diverged" => Error::Diverged("main".to_owned()),
        "other" => Error::Other("broken".to_owned()),
        "untyped" => return Some(anyhow!("network down").context("fetching")),
        _ => return None,
    };
    Some(error.into())
}

fn change(path: &str, kind: ChangeKind) -> Change {
    Change {
        path: path.to_owned(),
        kind,
    }
}

impl VcsClient for Recorder {
    fn private_directories(&self) -> Vec<PathBuf> {
        self.private.iter().cloned().collect()
    }

    fn resolve(&self, repo: Place, revision: String) -> FutureResult<String> {
        self.record(format!("resolve {} {revision}", held(&repo)));
        async move {
            if revision == "missing" {
                return Err(Error::NotFound(revision).into());
            }
            Ok(format!("sha:{revision}"))
        }
        .boxed()
    }

    fn read(
        &self, repo: Place, revision: String, path: String, limit: u64,
    ) -> FutureResult<Option<Entry>> {
        assert!(!repo.writable());
        self.record(format!("read {} {revision} {path} {limit}", held(&repo)));
        async move {
            match (revision.as_str(), path.as_str()) {
                ("unknown", _) => Err(Error::NotFound(revision).into()),
                ("past", "data/file") if limit < 3 => {
                    Err(Error::Invalid("over limit".into()).into())
                }
                ("past", "data/file") => Ok(Some(Entry::File(b"\xff\0\n".to_vec()))),
                ("past", "link") => Ok(Some(Entry::Link("data/file".into()))),
                ("past", "data" | "submodule") => Ok(Some(Entry::Other)),
                ("past", "missing") => Ok(None),
                _ => panic!("unexpected read of {path:?} at {revision:?}"),
            }
        }
        .boxed()
    }

    fn descends(&self, repo: Place, ancestor: String, descendant: String) -> FutureResult<bool> {
        self.record(format!("descends {} {ancestor} {descendant}", held(&repo)));
        async move {
            if let Some(fault) = fault(&ancestor) {
                return Err(fault);
            }
            Ok(ancestor != "unrelated")
        }
        .boxed()
    }

    fn head(&self, at: Place) -> FutureResult<String> {
        self.record(format!("head {}", held(&at)));
        let name = named(&at);
        async move {
            match name.as_str() {
                "plain" => Err(Error::NotARepository.into()),
                "unborn" => Err(Error::NotFound("HEAD".to_owned()).into()),
                _ => Ok("head-sha".to_owned()),
            }
        }
        .boxed()
    }

    fn commit(&self, at: Place, message: String) -> FutureResult<Option<String>> {
        self.record(format!("commit {} {message:?}", held(&at)));
        async move { Ok(Some(format!("c:{message}"))) }.boxed()
    }

    fn merge(
        &self, at: Place, revision: String, message: String, policy: Vec<Rule>,
    ) -> FutureResult<Merged> {
        let rules: Vec<String> =
            policy.iter().map(|rule| format!("{}={:?}", rule.pattern, rule.strategy)).collect();
        self.record(format!("merge {} {revision} {message:?} [{}]", held(&at), rules.join(",")));
        async move {
            if revision == "conflicting" {
                return Ok(Merged {
                    commit: None,
                    conflicts: vec!["z.lock".to_owned(), "Cargo.lock".to_owned()],
                });
            }
            Ok(Merged {
                commit: Some(format!("m:{revision}")),
                conflicts: vec![],
            })
        }
        .boxed()
    }

    fn log(&self, repo: Place, revision: String, base: String) -> FutureResult<Vec<LogEntry>> {
        self.record(format!("log {} {revision} {base}", held(&repo)));
        async move {
            if let Some(from) = revision.strip_prefix("long-") {
                let from: usize = from.parse()?;
                let chain = (from..LONG).map(|n| LogEntry {
                    id: format!("long-{n}"),
                    message: format!("commit {n}"),
                });
                return Ok(chain.collect());
            }
            Ok(vec![
                LogEntry {
                    id: format!("l2:{revision}"),
                    message: "second\n\nSlice: SLICE-002\n".to_owned(),
                },
                LogEntry {
                    id: format!("l1:{revision}"),
                    message: "first\n\nSlice: SLICE-001\n".to_owned(),
                },
            ])
        }
        .boxed()
    }

    fn init(&self, at: Place) -> FutureResult<()> {
        if self.lent_location {
            self.record("init lent location".to_owned());
            return async move {
                let origin = at.locate(Path::new("origin"), true)?;
                origin.dir().write("marker", "held")?;
                Ok(())
            }
            .boxed();
        }
        self.record(format!("init {}", held(&at)));
        let name = named(&at);
        async move {
            if name == "existing" {
                return Err(Error::Exists(name).into());
            }
            Ok(())
        }
        .boxed()
    }

    fn add(&self, repo: Place, at: Place, revision: String) -> FutureResult<()> {
        self.record(format!("add {} {} {revision}", held(&repo), held(&at)));
        let name = named(&at);
        async move {
            if name == "taken" {
                return Err(Error::Exists(name).into());
            }
            Ok(())
        }
        .boxed()
    }

    fn remove(&self, at: Place) -> FutureResult<()> {
        self.record(format!("remove {}", held(&at)));
        async { Ok(()) }.boxed()
    }

    fn pending(&self, at: Place) -> FutureResult<Vec<Change>> {
        self.record(format!("pending {}", held(&at)));
        let name = named(&at);
        async move {
            Ok(match name.as_str() {
                "dirty" => vec![
                    change("c.rs", ChangeKind::Deleted),
                    change("a.rs", ChangeKind::Added),
                    change("b.rs", ChangeKind::Modified),
                ],
                "big" => (0..LONG)
                    .rev()
                    .map(|n| change(&format!("f{n:04}.rs"), ChangeKind::Added))
                    .collect(),
                _ => vec![],
            })
        }
        .boxed()
    }

    fn clone_repo(
        &self, url: String, at: Place, options: CloneOptions, grants: Arc<Grants>,
    ) -> FutureResult<()> {
        self.record(format!("clone {url} {} depth={:?}", held(&at), options.depth));
        self.record_dial(&grants, &at);
        let located =
            if url.contains("://") { Ok(()) } else { self.locate(&at, Path::new(&url), false) };
        let name = named(&at);
        async move {
            located?;
            if name == "taken" {
                return Err(Error::Exists(name).into());
            }
            Ok(())
        }
        .boxed()
    }

    fn fetch(&self, repo: Place, remote: String, grants: Arc<Grants>) -> FutureResult<()> {
        self.record(format!("fetch {} {remote}", held(&repo)));
        self.record_dial(&grants, &repo);
        let located = self.locate_remote(&repo, &remote, false);
        async move { Ok(located?) }.boxed()
    }

    fn label(
        &self, repo: Place, name: String, revision: String, when: Option<Precondition>,
    ) -> FutureResult<Result<(), Conflict>> {
        self.record(format!("label {} {name} {revision} {}", held(&repo), expected(when.as_ref())));
        let bookmarks = Arc::clone(&self.bookmarks);
        async move {
            if !tracked(&name) {
                return Ok(Ok(()));
            }
            if name.starts_with("unchecked/") && when.is_some() {
                return Err(Error::Unsupported("no atomic check".to_owned()).into());
            }
            let mut table = bookmarks.lock();
            let current = table.get(&name).map(String::as_str);
            if let Some(when) = &when
                && !when.holds(current)
            {
                return Ok(Err(Conflict {
                    current: current.map(str::to_owned),
                }));
            }
            table.insert(name, revision);
            drop(table);
            Ok(Ok(()))
        }
        .boxed()
    }

    fn labelled(&self, repo: Place, name: String) -> FutureResult<String> {
        self.record(format!("labelled {} {name}", held(&repo)));
        let bookmarks = Arc::clone(&self.bookmarks);
        async move {
            if tracked(&name) {
                let found = bookmarks.lock().get(&name).cloned();
                return found.ok_or_else(|| Error::NotFound(name).into());
            }
            if name == "missing" {
                return Err(Error::NotFound(name).into());
            }
            Ok(format!("lbl:{name}"))
        }
        .boxed()
    }

    fn fetched(&self, repo: Place, remote: String, name: String) -> FutureResult<String> {
        self.record(format!("fetched {} {remote} {name}", held(&repo)));
        async move {
            if remote == "unknown" {
                return Err(Error::NotFound(remote).into());
            }
            if name == "missing" {
                return Err(Error::NotFound(name).into());
            }
            Ok(format!("rmt:{remote}:{name}"))
        }
        .boxed()
    }

    fn push(
        &self, repo: Place, remote: String, label: String, grants: Arc<Grants>,
    ) -> FutureResult<()> {
        self.record(format!("push {} {remote} {label}", held(&repo)));
        self.record_dial(&grants, &repo);
        let located = self.locate_remote(&repo, &remote, true);
        async move {
            located?;
            if remote == "moved" {
                return Err(Error::Diverged(label).into());
            }
            Ok(())
        }
        .boxed()
    }
}

// ------------------------------------------------------------------------
// Scenarios
// ------------------------------------------------------------------------

#[tokio::test]
async fn vcs_flow() {
    let project = scratch();
    for dir in ["dirty", "big"] {
        fs::create_dir(project.path().join(dir)).expect("creating a working copy");
    }
    let workspaces = scratch();
    fs::create_dir(workspaces.path().join("repo")).expect("creating the repository under `ws`");
    let nested = scratch();
    fs::create_dir(nested.path().join("repo")).expect("creating the repository under `ws/sub`");

    let recorder = Recorder::default();
    let deployment = Deployment::new().guest("guest", test_programs::VCS_FLOW).mounts([
        project.mount(true),
        workspaces.mount_as("ws", false),
        nested.mount_as("ws/sub", false),
    ]);
    run(&recorder, deployment).await;

    // Each `open` checked its workspace with a `head`, and each listing
    // read a page per backend call. A diverged push read back the remote
    // bookmark it reports. A path no preopen answers reached nothing.
    for created in ["fresh", ".cache/work", "clone"] {
        assert!(project.path().join(created).is_dir(), "host created `{created}`");
    }
    let root = shown(project.path());
    let [dirty, big, fresh, cache, clone] = ["dirty", "big", "fresh", ".cache/work", "clone"]
        .map(|subpath| shown(&project.path().join(subpath)));
    let (ws, sub) = (shown(&workspaces.path().join("repo")), shown(&nested.path().join("repo")));
    assert_eq!(
        recorder.calls(),
        [
            format!("head {root}"),
            format!("log {root} emery/rev sha:base"),
            format!("head {dirty}"),
            format!("pending {dirty}"),
            format!("init {fresh}"),
            format!("add {root} {cache} sha:main"),
            format!("remove {cache}"),
            format!("clone https://example.test/repo.git {clone} depth=Some(1)"),
            format!("fetch {clone} origin"),
            format!("fetched {clone} origin emery/rev"),
            format!("push {clone} origin emery/rev"),
            format!("push {clone} moved emery/rev"),
            format!("fetched {clone} moved emery/rev"),
            format!("log {root} long-0 sha:base"),
            format!("log {root} long-1000 sha:base"),
            format!("head {big}"),
            format!("pending {big}"),
            format!("pending {big}"),
            format!("head {ws}"),
            format!("head {ws}"),
            format!("head {sub}"),
            format!("head {sub}"),
        ]
    );

    // the unrestricted guest dials with every mount
    assert_eq!(recorder.grants(), vec![Grants::all(); 4]);
    assert_eq!(recorder.mounts(), vec![". ws ws/sub"; 4]);
}

#[tokio::test]
async fn vcs_grants() {
    let project = scratch();
    let hidden = scratch();
    fs::create_dir(hidden.path().join("origin")).expect("creating the hidden repository");
    let grants = Grants::all().hosts(["example.test", "git.example.net:22"]).writable_mounts(["."]);
    let recorder = Recorder::with_remotes([("hidden", hidden.path().join("origin"))]);
    let guest =
        GuestEntry::new("guest", test_programs::VCS_GRANTS).command().grants(grants.clone());
    let deployment = Deployment::new()
        .entry(guest)
        .mount(project.mount(true))
        .mount(hidden.mount_as("hidden", true));
    run(&recorder, deployment).await;

    // the backend got the grants whole, port limit included, and every place
    // held the one mount the grants name, so `hidden` located nothing
    assert_eq!(recorder.grants(), vec![grants; 4]);
    assert_eq!(recorder.mounts(), vec!["."; 4]);
    assert!(!recorder.calls().iter().any(|call| call.starts_with("located")));
}

#[tokio::test]
async fn vcs_addresses() {
    // the mount sits one level down, so the repository beside it is outside every mount
    let outside = scratch();
    let project = outside.path().join("project");
    let repo = outside.path().join("repo");
    for dir in [project.join("origin"), repo.clone()] {
        fs::create_dir_all(dir).expect("creating a repository");
    }
    let readonly = scratch();
    fs::create_dir(readonly.path().join("origin")).expect("creating the read-only repository");

    let recorder = Recorder::with_remotes([
        ("inside", project.join("origin")),
        ("outside", repo.clone()),
        ("readonly", readonly.path().join("origin")),
    ]);
    let mount = Mount {
        name: ".".to_owned(),
        path: project.clone(),
        writable: true,
    };
    let (repo, missing) = (shown(&repo), shown(&outside.path().join("missing")));
    let tokened = "https://x-access-token:vcs-secret-marker@example.test/repo.git";
    let deployment = Deployment::new()
        .guest("guest", test_programs::VCS_ADDRESSES)
        .mounts([mount, readonly.mount_as("ro", false)])
        .args([repo.as_str(), missing.as_str(), tokened]);
    let run = run(&recorder, deployment).await;

    // only the addresses beneath the mounts located a place
    let [refused, clone, origin, cloned] =
        ["refused", "clone", "origin", "tokened"].map(|subpath| shown(&project.join(subpath)));
    let ro_origin = shown(&readonly.path().join("origin"));
    assert_eq!(
        recorder.calls(),
        [
            format!("clone {repo} {refused} depth=None"),
            format!("clone {missing} {refused} depth=None"),
            format!("clone ../escape {refused} depth=None"),
            format!("clone ../absent {refused} depth=None"),
            format!("clone ../origin {clone} depth=None"),
            format!("located {origin}"),
            format!("fetch {clone} inside"),
            format!("located {origin}"),
            format!("fetch {clone} outside"),
            format!("fetch {clone} readonly"),
            format!("located {ro_origin}"),
            format!("push {clone} readonly main"),
            format!("push {clone} inside main"),
            format!("located {origin}"),
            format!("clone {tokened} {cloned} depth=None"),
        ]
    );
    assert!(
        fs::symlink_metadata(project.join("escape")).is_ok_and(|meta| meta.is_symlink()),
        "the guest planted `escape` through the mount"
    );

    // the token in the clone's address reached the backend, never the host's logs
    assert!(run.logs.contains("wasi:cli/run exited"), "the host's logs: {}", run.logs);
    assert!(!run.logs.contains("vcs-secret-marker"), "the token reached the host's logs");
}

#[tokio::test]
async fn vcs_workspace() {
    let project = scratch();
    for dir in ["plain", "unborn", "dirty", "work"] {
        fs::create_dir(project.path().join(dir)).expect("creating a working copy");
    }

    let recorder = Recorder::default();
    let deployment =
        Deployment::new().guest("guest", test_programs::VCS_WORKSPACE).mount(project.mount(true));
    run(&recorder, deployment).await;

    // The refusals the host makes itself reached no backend call: a zero
    // `limit`, a log with no base, a removed handle, and a clone of no
    // depth. A merge into pending changes reached only the `pending` that
    // found them, and a diverged push read back the remote bookmark it
    // reports.
    let root = shown(project.path());
    let [fresh, existing, plain, unborn, dirty, work, cache, taken, clone] =
        ["fresh", "existing", "plain", "unborn", "dirty", "work", ".cache/work", "taken", "clone"]
            .map(|subpath| shown(&project.path().join(subpath)));
    assert_eq!(
        recorder.calls(),
        [
            format!("head {root}"),
            format!("init {fresh}"),
            format!("head {fresh}"),
            format!("init {existing}"),
            format!("head {plain}"),
            format!("resolve {root} main"),
            format!("resolve {root} missing"),
            format!("descends {root} sha:base sha:main"),
            format!("labelled {root} emery/rev"),
            format!("labelled {root} missing"),
            format!("head {unborn}"),
            format!("head {unborn}"),
            format!("log {root} long-999 sha:base"),
            format!("log {root} long-1000 sha:base"),
            format!("head {dirty}"),
            format!("pending {dirty}"),
            format!("pending {dirty}"),
            format!("pending {dirty}"),
            format!("label {root} emery/rev sha:main none"),
            format!("head {work}"),
            format!("commit {work} \"seal it\""),
            format!("pending {work}"),
            format!("merge {work} feature \"merge it\" [*.lock=Strategy::Ours]"),
            format!("pending {work}"),
            format!("merge {work} conflicting \"merge it\" []"),
            format!("pending {dirty}"),
            format!("add {root} {cache} sha:main"),
            format!("head {cache}"),
            format!("remove {cache}"),
            format!("add {root} {taken} sha:main"),
            format!("clone https://example.test/repo.git {taken} depth=Some(1)"),
            format!("clone https://example.test/repo.git {clone} depth=Some(1)"),
            format!("fetch {clone} origin"),
            format!("fetched {clone} origin emery/rev"),
            format!("fetched {clone} origin missing"),
            format!("fetched {clone} unknown emery/rev"),
            format!("push {clone} origin emery/rev"),
            format!("push {clone} moved emery/rev"),
            format!("fetched {clone} moved emery/rev"),
        ]
    );
}

#[tokio::test]
async fn vcs_lent_location() {
    let project = scratch();
    for path in ["work/origin", "replacement/origin"] {
        fs::create_dir_all(project.path().join(path)).expect("creating local addresses");
    }
    let recorder = Recorder {
        lent_location: true,
        ..Recorder::default()
    };
    let status = Deployment::new()
        .guest("lender", test_programs::MOUNTS_LEND_INTEGRATIONS)
        .command("lender")
        .entry(
            GuestEntry::new("consumer", test_programs::VCS_LENT_LOCATION)
                .grants(Grants::none().mounts(["project"]).interfaces(["wasi:*", "omnia:vcs"])),
        )
        .mount(project.mount_as("project", true))
        .args(["vcs"])
        .run(Backends::defaults().await.vcs(recorder.clone()), |deployment| {
            deployment.host::<WasiMounts>()?.host::<WasiVcs>()?.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("running VCS with a renamed lend");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(recorder.calls(), ["init lent location"]);
    assert_eq!(project.read("held/origin/marker").as_deref(), Some(&b"held"[..]));
    assert_eq!(project.read("work/origin/marker"), None);
}

// The backend keeps `git` from every guest. A mount overlapping it stops
// assembly, though the guest's grants hold no mount and nothing runs.
#[tokio::test]
async fn vcs_private_directories() {
    let root = scratch();
    for dir in ["git/mirrors", "git-x", "data", "conf"] {
        fs::create_dir_all(root.path().join(dir)).expect("creating the layout");
    }
    root.write("file", "not a directory");
    let at = |relative: &str| root.path().join(relative);
    let git = at("git");

    // the mount resolves against its manifest's directory, the private
    // directory against the current one
    root.write("conf/omnia.toml", "[[mount]]\nname = \"repo\"\npath = \"../git\"\n");
    let manifest = Deployment::from(ManifestSource::Path(at("conf/omnia.toml")));
    for (deployment, private, name) in [
        (Deployment::new().mount(mount("repo", &git, false)), git.clone(), "repo"),
        (Deployment::new().mount(mount("top", root.path(), true)), git.clone(), "top"),
        (
            Deployment::new().mount(mount("mirrors", &at("git/mirrors"), false)),
            git.clone(),
            "mirrors",
        ),
        (manifest, from_current(&git), "repo"),
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("git", at("alias")).expect("linking `alias`");
            (
                Deployment::new().mount(mount("mirrors", &at("git/mirrors"), false)),
                at("alias"),
                "mirrors",
            )
        },
    ] {
        let recorder = Recorder::keeping(&private);
        let error = boot(&recorder, deployment).await.expect_err("an overlapping mount is refused");
        let detail = format!("{error:#}");
        assert!(detail.contains(&format!("the mount `{name}`")), "{detail}");
        assert!(detail.contains(&format!("overlaps {}", private.display())), "{detail}");
        if private != git {
            assert!(detail.contains(&format!("resolved to {}", git.display())), "{detail}");
        }
        assert!(detail.contains(std::any::type_name::<WasiVcs>()), "{detail}");
        assert!(recorder.calls().is_empty(), "no guest ran");
    }

    // a private directory that is not one stops assembly too
    for (private, reason) in [
        (at("absent"), "resolving"),
        (at("file"), "is not a directory"),
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("absent", at("dangling")).expect("linking `dangling`");
            (at("dangling"), "resolving")
        },
    ] {
        let deployment = Deployment::new().mount(mount("data", &at("data"), false));
        let error = boot(&Recorder::keeping(&private), deployment)
            .await
            .expect_err("an unresolved private directory is refused");
        let detail = format!("{error:#}");
        assert!(detail.contains(&format!("checking {}", private.display())), "{detail}");
        assert!(detail.contains(reason), "{detail}");
    }

    // a sibling sharing a text prefix is disjoint, and only the effective
    // mount of an overridden name counts
    for deployment in [
        Deployment::new().mount(mount("repo", &at("git-x"), true)),
        Deployment::new().mounts([mount("repo", &git, true), mount("repo", &at("data"), true)]),
    ] {
        boot(&Recorder::keeping(&git), deployment).await.expect("a disjoint layout boots");
    }

    // the mount moves under the private directory between build and assembly
    let data = at("data");
    let Err(error) = Deployment::new()
        .entry(guest())
        .mount(mount("data", &data, false))
        .boot(Backends::defaults().await.vcs(Recorder::keeping(&git)), |deployment| {
            deployment.host::<WasiVcs>()?.host::<WasiOtel>()?;
            fs::rename(&data, git.join("moved"))?;
            fs::create_dir(&data)?;
            Ok(())
        })
        .await
    else {
        panic!("assembly accepted a replacement directory at the mount path");
    };
    let detail = format!("{error:#}");
    assert!(detail.contains("mount `data`"), "{detail}");
    assert!(detail.contains("directory opened at startup"), "{detail}");

    // the generated wiring asks the bundle it is handed
    let recorder = Recorder::keeping(&git);
    let error = Deployment::new()
        .entry(guest())
        .mount(mount("repo", &git, false))
        .run_with::<wired::Hooks, _>(Backends::defaults().await.vcs(recorder.clone()))
        .await
        .expect_err("an overlapping mount is refused");
    assert!(format!("{error:#}").contains("the mount `repo`"), "{error:#}");
    assert!(recorder.calls().is_empty(), "no guest ran");
}

#[tokio::test]
async fn vcs_preconditions() {
    let project = scratch();

    let recorder = Recorder::default();
    let deployment = Deployment::new()
        .guest("guest", test_programs::VCS_PRECONDITIONS)
        .mount(project.mount(true));
    run(&recorder, deployment).await;

    // Every move reached the backend with the precondition the guest held,
    // and every one the backend could not check changed nothing, leaving
    // only the unconditional move.
    let root = shown(project.path());
    let labels: Vec<String> =
        recorder.calls().into_iter().filter(|call| call.starts_with("label ")).collect();
    let table = |scope: &str| {
        [
            format!("label {root} {scope}/guarded sha:two matches:sha:one"),
            format!("label {root} {scope}/guarded sha:one absent"),
            format!("label {root} {scope}/guarded sha:two absent"),
            format!("label {root} {scope}/guarded sha:one matches:sha:two"),
            format!("label {root} {scope}/guarded sha:two matches:sha:one"),
            format!("label {root} {scope}/guarded sha:one none"),
        ]
    };
    assert_eq!(labels, [table("guarded"), table("unchecked")].concat());
    let bookmarks = recorder.bookmarks.lock().clone();
    assert_eq!(
        bookmarks,
        BTreeMap::from([
            ("guarded/guarded".to_owned(), "sha:one".to_owned()),
            ("unchecked/guarded".to_owned(), "sha:one".to_owned()),
        ])
    );
}

#[tokio::test]
async fn vcs_locations() {
    // the mount sits one level down, so whatever escapes through `up` lands
    // in this test's own scratch rather than the shared temp directory
    let outside = scratch();
    let project = outside.path().join("project");
    fs::create_dir_all(project.join("nested")).expect("creating nested dir");
    let readonly = scratch();

    let mount = Mount {
        name: ".".to_owned(),
        path: project.clone(),
        writable: true,
    };
    let extra: &[&str] = if cfg!(windows) { &["C:evil", "C:/evil"] } else { &[] };
    let recorder = Recorder::default();
    let deployment = Deployment::new()
        .guest("guest", test_programs::VCS_LOCATIONS)
        .mounts([mount, readonly.mount_as("ro", false)])
        .args(extra.iter().copied());
    run(&recorder, deployment).await;

    // Only the workspace on the read-only mount and the one at the new
    // subpath reached the backend; every refusal was the host's, before any
    // call.
    let (ro, fresh) = (shown(readonly.path()), shown(&project.join("fresh/repo")));
    assert_eq!(
        recorder.calls(),
        [
            format!("head {ro}"),
            format!("head {ro}"),
            format!("init {fresh}"),
            format!("head {fresh}"),
            format!("head {fresh}"),
        ]
    );
    for link in ["escape", "up", "dangling"] {
        assert!(
            fs::symlink_metadata(project.join(link)).is_ok_and(|meta| meta.is_symlink()),
            "the guest planted `{link}` through the mount"
        );
    }
    assert!(!project.join("nowhere").exists(), "no link target was materialized");
    assert!(
        !outside.path().join("omnia-vcs-locations-outside").exists(),
        "nothing was laid down through `up`"
    );
    assert!(!readonly.path().join("fresh").exists(), "nothing was laid down beneath `ro`");
}

// The deployment declares `data` writable, but the guest's grants reach it read-only.
#[tokio::test]
async fn vcs_read_only() {
    let data = scratch();
    let grants = Grants::none().mounts(["data"]).interfaces(["*"]);
    let recorder = Recorder::default();
    let guest = GuestEntry::new("guest", test_programs::VCS_READ_ONLY).command().grants(grants);
    run(&recorder, Deployment::new().entry(guest).mount(data.mount_as("data", true))).await;

    let root = shown(data.path());
    assert_eq!(
        recorder.calls(),
        [
            format!("head {root}"),
            format!("head {root}"),
            format!("read {root} past data/file 3"),
            format!("read {root} past data/file 2"),
            format!("read {root} past link 8"),
            format!("read {root} past data 8"),
            format!("read {root} past submodule 8"),
            format!("read {root} past missing 8"),
            format!("read {root} unknown data/file 8"),
        ]
    );
    assert!(fs::read_dir(data.path()).expect("data mount").next().is_none());
}

#[tokio::test]
async fn vcs_error_codes() {
    let project = scratch();

    let recorder = Recorder::default();
    let deployment =
        Deployment::new().guest("guest", test_programs::VCS_ERROR_CODES).mount(project.mount(true));
    run(&recorder, deployment).await;

    let root = shown(project.path());
    assert_eq!(
        recorder.calls(),
        [
            format!("head {root}"),
            format!("descends {root} not-a-repository sha:main"),
            format!("descends {root} exists sha:main"),
            format!("descends {root} not-found sha:main"),
            format!("descends {root} pending sha:main"),
            format!("descends {root} denied sha:main"),
            format!("descends {root} invalid sha:main"),
            format!("descends {root} unsupported sha:main"),
            format!("descends {root} access sha:main"),
            format!("descends {root} diverged sha:main"),
            format!("descends {root} other sha:main"),
            format!("descends {root} untyped sha:main"),
        ]
    );
}
