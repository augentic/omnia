//! `omnia::runtime!` wiring and manifest lowering.

use std::future::{Future, ready};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use omnia::wasmtime::component::Linker;
use omnia::{
    DeploymentBuilder, Digest, ExitStatus, Grants, GuestEntry, Host, HostCtx, Manifest,
    ManifestSource, Mount, PluginsConfig, Provides, RegistryConfig, Runtime, SourceSpec, StoreCtx,
};

trait TagClient: Send + Sync + 'static {
    fn id(&self) -> usize;
}

#[derive(HostCtx)]
#[host_ctx(client = TagClient, crate = omnia)]
struct WasiAlpha;

impl<B: Provides<Self>> Host<B> for WasiAlpha {
    fn add_to_linker(_linker: &mut Linker<StoreCtx<B>>) -> omnia::anyhow::Result<()> {
        Ok(())
    }

    fn run(runtime: &Runtime<B>) -> impl Future<Output = omnia::anyhow::Result<()>> + Send {
        let mut backends = runtime.backends().clone();
        assert_eq!(Provides::<Self>::borrow(&mut backends).id(), 1);
        ready(Ok(()))
    }
}

#[derive(HostCtx)]
#[host_ctx(client = TagClient, crate = omnia)]
struct WasiBeta;

impl<B: Provides<Self>> Host<B> for WasiBeta {
    fn add_to_linker(_linker: &mut Linker<StoreCtx<B>>) -> omnia::anyhow::Result<()> {
        Ok(())
    }

    fn run(runtime: &Runtime<B>) -> impl Future<Output = omnia::anyhow::Result<()>> + Send {
        let mut backends = runtime.backends().clone();
        assert_eq!(Provides::<Self>::borrow(&mut backends).id(), 1);
        ready(Ok(()))
    }
}

#[derive(HostCtx)]
#[host_ctx(client = TagClient, crate = omnia)]
struct WasiGamma;

impl<B: Provides<Self>> Host<B> for WasiGamma {
    fn add_to_linker(_linker: &mut Linker<StoreCtx<B>>) -> omnia::anyhow::Result<()> {
        Ok(())
    }

    fn run(runtime: &Runtime<B>) -> impl Future<Output = omnia::anyhow::Result<()>> + Send {
        let mut backends = runtime.backends().clone();
        assert_eq!(Provides::<Self>::borrow(&mut backends).id(), 1);
        ready(Ok(()))
    }
}

#[derive(Clone, Copy)]
struct StubClient;

impl TagClient for StubClient {
    fn id(&self) -> usize {
        1
    }
}

#[derive(Clone, Copy)]
struct StubBundle(StubClient);

impl Provides<WasiAlpha> for StubBundle {
    fn borrow(&mut self) -> &dyn TagClient {
        &self.0
    }
}

impl Provides<WasiBeta> for StubBundle {
    fn borrow(&mut self) -> &dyn TagClient {
        &self.0
    }
}

impl Provides<WasiGamma> for StubBundle {
    fn borrow(&mut self) -> &dyn TagClient {
        &self.0
    }
}

mod connect_options {
    use std::future::{Future, ready};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{TagClient, WasiAlpha, WasiBeta, WasiGamma};

    pub static OPT_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static OPT_ARG: Mutex<Option<&'static str>> = Mutex::new(None);
    pub static PLAIN_CONNECTS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Copy)]
    struct Opts(&'static str);

    impl omnia::FromEnv for Opts {
        fn load_env() -> omnia::anyhow::Result<Self> {
            Ok(Self("env"))
        }
    }

    #[derive(Clone)]
    struct OptBackend(usize);

    impl TagClient for OptBackend {
        fn id(&self) -> usize {
            self.0
        }
    }

    impl omnia::Connect for OptBackend {
        type ConnectOptions = Opts;

        fn connect_with(
            options: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            let id = OPT_CONNECTS.fetch_add(1, Ordering::SeqCst) + 1;
            *OPT_ARG.lock().expect("mutex") = Some(options.0);
            ready(Ok(Self(id)))
        }
    }

    #[derive(Clone)]
    struct PlainBackend(usize);

    impl TagClient for PlainBackend {
        fn id(&self) -> usize {
            self.0
        }
    }

    impl omnia::Connect for PlainBackend {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _options: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            let id = PLAIN_CONNECTS.fetch_add(1, Ordering::SeqCst) + 1;
            ready(Ok(Self(id)))
        }
    }

    omnia::runtime!({
        hosts: {
            WasiAlpha: OptBackend(Opts("custom")),
            WasiBeta: PlainBackend,
            WasiGamma: OptBackend(Opts("custom")),
        },
    });
}

// A `match` row connects the arm its scrutinee selects. The two matches are
// the same text, guards included, so those rows share one connection. The
// `#[cfg(any())]` arm names a backend that does not exist, and compiles only
// because the attribute is copied through.
mod match_row {
    use std::future::{Future, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use omnia::wasmtime::component::Linker;
    use omnia::{Host, HostCtx, Provides, Runtime, StoreCtx};

    use super::TagClient;

    pub static PICK: AtomicUsize = AtomicUsize::new(0);
    pub static LEFT_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static RIGHT_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static RIGHT_OPTIONS: AtomicUsize = AtomicUsize::new(0);
    pub static RIGHT_TAG: AtomicUsize = AtomicUsize::new(0);
    pub static FALLBACK_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static PLAIN_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static SEEN_ALPHA: AtomicUsize = AtomicUsize::new(0);
    pub static SEEN_BETA: AtomicUsize = AtomicUsize::new(0);

    struct Choice(u8);

    // `2` is a value neither arm accepts, so the scrutinee fails before the match
    fn choice() -> omnia::anyhow::Result<Choice> {
        match PICK.load(Ordering::SeqCst) {
            0 => Ok(Choice(0)),
            1 => Ok(Choice(1)),
            _ => Err(omnia::anyhow::Error::msg("no backend for this value")),
        }
    }

    const fn is_left(tag: u8) -> bool {
        tag == 0
    }

    const fn is_right(tag: u8) -> bool {
        tag == 1
    }

    fn right_options(tag: u8) -> omnia::NoOptions {
        RIGHT_OPTIONS.fetch_add(1, Ordering::SeqCst);
        RIGHT_TAG.store(usize::from(tag), Ordering::SeqCst);
        omnia::NoOptions
    }

    #[derive(Clone)]
    struct LeftBackend;

    #[derive(Clone)]
    struct RightBackend;

    #[derive(Clone)]
    struct PlainBackend;

    #[derive(Clone)]
    struct Fallback;

    impl TagClient for LeftBackend {
        fn id(&self) -> usize {
            1
        }
    }

    impl TagClient for RightBackend {
        fn id(&self) -> usize {
            2
        }
    }

    impl TagClient for PlainBackend {
        fn id(&self) -> usize {
            0
        }
    }

    impl TagClient for Fallback {
        fn id(&self) -> usize {
            9
        }
    }

    impl omnia::Connect for LeftBackend {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            LEFT_CONNECTS.fetch_add(1, Ordering::SeqCst);
            ready(Ok(Self))
        }
    }

    impl omnia::Connect for RightBackend {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            RIGHT_CONNECTS.fetch_add(1, Ordering::SeqCst);
            ready(Ok(Self))
        }
    }

    impl omnia::Connect for PlainBackend {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            PLAIN_CONNECTS.fetch_add(1, Ordering::SeqCst);
            ready(Ok(Self))
        }
    }

    impl omnia::Connect for Fallback {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            FALLBACK_CONNECTS.fetch_add(1, Ordering::SeqCst);
            ready(Ok(Self))
        }
    }

    #[derive(HostCtx)]
    #[host_ctx(client = TagClient, crate = omnia)]
    struct WasiAlpha;

    impl<B: Provides<Self>> Host<B> for WasiAlpha {
        fn add_to_linker(_linker: &mut Linker<StoreCtx<B>>) -> omnia::anyhow::Result<()> {
            Ok(())
        }

        fn run(runtime: &Runtime<B>) -> impl Future<Output = omnia::anyhow::Result<()>> + Send {
            let mut backends = runtime.backends().clone();
            SEEN_ALPHA.store(Provides::<Self>::borrow(&mut backends).id(), Ordering::SeqCst);
            ready(Ok(()))
        }
    }

    #[derive(HostCtx)]
    #[host_ctx(client = TagClient, crate = omnia)]
    struct WasiBeta;

    impl<B: Provides<Self>> Host<B> for WasiBeta {
        fn add_to_linker(_linker: &mut Linker<StoreCtx<B>>) -> omnia::anyhow::Result<()> {
            Ok(())
        }

        fn run(runtime: &Runtime<B>) -> impl Future<Output = omnia::anyhow::Result<()>> + Send {
            let mut backends = runtime.backends().clone();
            SEEN_BETA.store(Provides::<Self>::borrow(&mut backends).id(), Ordering::SeqCst);
            ready(Ok(()))
        }
    }

    #[derive(HostCtx)]
    #[host_ctx(client = TagClient, crate = omnia)]
    struct WasiGamma;

    impl<B: Provides<Self>> Host<B> for WasiGamma {
        fn add_to_linker(_linker: &mut Linker<StoreCtx<B>>) -> omnia::anyhow::Result<()> {
            Ok(())
        }

        fn run(_runtime: &Runtime<B>) -> impl Future<Output = omnia::anyhow::Result<()>> + Send {
            ready(Ok(()))
        }
    }

    #[derive(Clone, Copy)]
    struct MatchedStub;

    impl TagClient for MatchedStub {
        fn id(&self) -> usize {
            0
        }
    }

    #[derive(Clone, Copy)]
    pub struct MatchedBundle(MatchedStub);

    impl Provides<WasiAlpha> for MatchedBundle {
        fn borrow(&mut self) -> &dyn TagClient {
            &self.0
        }
    }

    impl Provides<WasiBeta> for MatchedBundle {
        fn borrow(&mut self) -> &dyn TagClient {
            &self.0
        }
    }

    impl Provides<WasiGamma> for MatchedBundle {
        fn borrow(&mut self) -> &dyn TagClient {
            &self.0
        }
    }

    omnia::runtime!({
        hosts: {
            WasiAlpha: match choice()? {
                Choice(tag) if is_left(tag) => LeftBackend,
                Choice(tag) if is_right(tag) => RightBackend(right_options(tag)),
                #[cfg(any())]
                Choice(tag) if tag == 9 => MissingBackend,
                Choice(_) => Fallback,
            },
            WasiBeta: match choice()? {
                Choice(tag) if is_left(tag) => LeftBackend,
                Choice(tag) if is_right(tag) => RightBackend(right_options(tag)),
                #[cfg(any())]
                Choice(tag) if tag == 9 => MissingBackend,
                Choice(_) => Fallback
            },
            WasiGamma: PlainBackend,
        },
    });
}

mod manifest_file {
    omnia::runtime!({
        manifest: concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
    });
}

mod embedded_guests {
    omnia::runtime!({
        mode: command,
        guests: [
            { path: "../Cargo.toml", command: true, grants: all },
            { path: concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"), grants: all },
        ],
        plugins: { store: "store" },
    });
}

mod deployment_keys {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn project_root() -> PathBuf {
        PathBuf::from("/workspace/project")
    }

    fn store_root() -> PathBuf {
        PathBuf::from("/workspace/store")
    }

    // a grant's `writable` is any `bool` expression, as a mount's is
    const REVIEW: bool = true;

    // The macro must evaluate the names in declaration order, once each.
    fn next_mount() -> &'static str {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        ["project", "store"][NEXT.fetch_add(1, Ordering::Relaxed) % 2]
    }

    omnia::runtime!({
        mode: command,
        guests: [
            {
                name: "specify",
                path: "../Cargo.toml",
                command: true,
                grants: {
                    env: ["SPECIFY_*"],
                    mounts: [
                        { let name = "STORE"; name.to_ascii_lowercase() },
                        { name: "project", writable: !REVIEW },
                    ],
                    hosts: ["api.example.com", "*.cdn.example.com"],
                    guests: ["target:*"],
                    interfaces: ["wasi:*", "omnia:otel"],
                },
            },
            { name: "target:mock", path: "runtime.rs", grants: {} },
            {
                package: "acme:tool@1.2.3",
                grants: all,
                digest: "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                routes: {
                    http: ["/", concat!("/", "api")],
                    messaging: ["orders.>"],
                    websocket: ["chat.*"],
                },
            },
            {
                name: "pinned",
                package: "acme:tool@2.0.0",
                grants: all,
                digest: "sha256:E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
            },
        ],
        mounts: [
            { name: "project", path: project_root(), writable: true },
            { name: "store", path: store_root() },
        ],
        env: {
            inherit: ["SPECIFY_*", "HOME"],
        },
        plugins: {
            store: "~/.app/store",
            registries: "default_registry = \"ghcr.io\"\n",
            paths: [concat!("st", "ore")],
            grants: {
                mounts: [{ name: next_mount() }, { name: next_mount(), writable: true }],
                interfaces: [],
            },
        },
    });
}

// Non-adjacent rows sharing `Backend(options)` share one `connect_with` call.
#[test]
fn connect_options() {
    let _ = (connect_options::main, omnia::run_with::<StubBundle, connect_options::Hooks>);

    let empty = connect_options::manifest().into_manifest().expect("default inline manifest");
    assert!(empty.guests.is_empty());

    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let status =
        connect_options::run(DeploymentBuilder::new().manifest(guest)).expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(connect_options::OPT_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(*connect_options::OPT_ARG.lock().expect("mutex"), Some("custom"));
    assert_eq!(connect_options::PLAIN_CONNECTS.load(Ordering::SeqCst), 1);

    // the generated `Hooks` drive the same host wiring over a caller-supplied
    // bundle, and `omnia::run_with` connects nothing
    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio");
    let status = rt
        .block_on(async {
            let deployment = DeploymentBuilder::new().manifest(guest).build::<StubBundle>().await?;
            omnia::run_with::<_, connect_options::Hooks>(deployment, StubBundle(StubClient)).await
        })
        .expect("run_with succeeds");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(connect_options::OPT_CONNECTS.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn guest_without_grants() {
    let text = format!(
        "[[guest]]\nname = \"reach\"\nsource.path = {:?}\ncommand = true\n",
        test_programs::GRANTS_REACH
    );
    let missing: Manifest = toml::from_str(&text).expect("the declaration parses");
    let Err(error) = DeploymentBuilder::new().manifest(missing).build::<()>().await else {
        panic!("a declared guest must state its grants");
    };
    let error = error.to_string();
    for expected in ["guest `reach`", "[guest.grants]", "grants = \"all\""] {
        assert!(error.contains(expected), "{error}");
    }

    let explicit = toml::from_str(&(text + "grants = \"all\"\n")).expect("explicit all parses");
    assert_unrestricted_reach(explicit).await;
}

#[tokio::test]
async fn programmatic_guest_without_grants() {
    let manifest = Manifest::new().guest(GuestEntry::new("rust-guest", "unused.wasm"));
    let Err(error) = DeploymentBuilder::new().manifest(manifest).build::<()>().await else {
        panic!("a Rust guest must state its grants");
    };
    let error = error.to_string();
    assert!(
        error.contains("guest `rust-guest`") && error.contains("GuestEntry::grants"),
        "{error}"
    );
}

#[tokio::test]
async fn from_wasm_unrestricted() {
    let manifest = Manifest::from_wasm(test_programs::GRANTS_REACH).expect("reading grants guest");
    assert_unrestricted_reach(manifest).await;
}

async fn assert_unrestricted_reach(manifest: Manifest) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest = manifest
        .mounts([("src", "src"), ("tests", "tests")].map(|(name, path)| Mount {
            name: name.to_owned(),
            path: root.join(path),
            writable: false,
        }))
        .inherit(["CARGO_MANIFEST_DIR", "CARGO_PKG_NAME"]);
    let mut args = ["CARGO_MANIFEST_DIR", "CARGO_PKG_NAME"]
        .map(|name| format!("{name}={}", std::env::var(name).expect("Cargo sets the variable")))
        .to_vec();
    args.extend(["src".to_owned(), "tests".to_owned()]);
    let deployment = DeploymentBuilder::new()
        .mode(omnia::Mode::Command)
        .manifest(manifest)
        .args(args)
        .build::<()>()
        .await
        .expect("build");
    let runtime = deployment.assemble(()).await.expect("boot");
    assert_eq!(runtime.run_command().await.expect("guest runs"), ExitStatus::SUCCESS);
    runtime.shutdown();
}

// A store a guest could write through a mount would let it rewrite what the
// deployment loads, so only a read-only mount over the store builds.
#[tokio::test]
async fn store_beneath_mount() {
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("store_beneath_mount");
    std::fs::create_dir_all(&out).expect("creating the mount");
    let deployment = |writable: bool| {
        let manifest = Manifest::new()
            .guest(GuestEntry::new("app", "./app.wasm").grants(Grants::all()))
            .mounts([Mount {
                name: "out".to_owned(),
                path: out.clone(),
                writable,
            }])
            .store(out.join("store"));
        DeploymentBuilder::new().manifest(manifest).build::<()>()
    };

    let Err(err) = deployment(true).await else {
        panic!("a store beneath a writable mount was accepted");
    };
    assert!(
        format!("{err:#}").contains("lies beneath the writable mount `out`"),
        "unexpected error: {err:#}"
    );
    deployment(false).await.expect("a read-only mount over the store builds");
}

// The builder reads no `OMNIA_MANIFEST`; only the generated `main` honors it.
#[test]
fn no_manifest() {
    let err = connect_options::run(DeploymentBuilder::new()).expect_err("`run` needs a manifest");
    assert!(format!("{err:#}").contains("no deployment manifest supplied"), "{err:#}");
}

// Each arm, then a value neither arm accepts. The guard decides the arm, the
// two matches connect once though only one ends in a comma, and the failing
// value connects nothing.
#[test]
fn match_row() {
    let _ = (match_row::main, omnia::run_with::<match_row::MatchedBundle, match_row::Hooks>);

    let boot = |pick: usize| {
        match_row::PICK.store(pick, Ordering::SeqCst);
        let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
        match_row::run(DeploymentBuilder::new().manifest(guest))
    };

    let status = boot(0).expect("left arm");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(match_row::LEFT_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::RIGHT_CONNECTS.load(Ordering::SeqCst), 0);
    assert_eq!(match_row::RIGHT_OPTIONS.load(Ordering::SeqCst), 0);
    assert_eq!(match_row::FALLBACK_CONNECTS.load(Ordering::SeqCst), 0);
    assert_eq!(match_row::PLAIN_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::SEEN_ALPHA.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::SEEN_BETA.load(Ordering::SeqCst), 1);

    let status = boot(1).expect("right arm");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(match_row::LEFT_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::RIGHT_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::RIGHT_OPTIONS.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::RIGHT_TAG.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::FALLBACK_CONNECTS.load(Ordering::SeqCst), 0);
    assert_eq!(match_row::PLAIN_CONNECTS.load(Ordering::SeqCst), 2);
    assert_eq!(match_row::SEEN_ALPHA.load(Ordering::SeqCst), 2);
    assert_eq!(match_row::SEEN_BETA.load(Ordering::SeqCst), 2);

    let left = match_row::LEFT_CONNECTS.load(Ordering::SeqCst);
    let right = match_row::RIGHT_CONNECTS.load(Ordering::SeqCst);
    let plain = match_row::PLAIN_CONNECTS.load(Ordering::SeqCst);
    let err = boot(2).expect_err("a failing value stops startup");
    let shown = format!("{err:#}");
    let context =
        shown.find("connecting backends").unwrap_or_else(|| panic!("startup context: {shown}"));
    let own = shown
        .find("no backend for this value")
        .unwrap_or_else(|| panic!("the value's error: {shown}"));
    assert!(context < own, "{shown}");
    assert_eq!(match_row::LEFT_CONNECTS.load(Ordering::SeqCst), left);
    assert_eq!(match_row::RIGHT_CONNECTS.load(Ordering::SeqCst), right);
    assert_eq!(match_row::RIGHT_OPTIONS.load(Ordering::SeqCst), 1);
    assert_eq!(match_row::FALLBACK_CONNECTS.load(Ordering::SeqCst), 0);
    assert_eq!(match_row::PLAIN_CONNECTS.load(Ordering::SeqCst), plain);
}

#[test]
fn inline_deployment() {
    let _ = (embedded_guests::main, embedded_guests::run);
    let _ = (manifest_file::main, manifest_file::run);
    let _ = (deployment_keys::main, deployment_keys::run);

    // stem-derived names, `command: true` vs default `false`, and macro-valued `path:`
    let embedded = embedded_guests::manifest().into_manifest().expect("inline manifest");
    let [cargo, readme] = embedded.guests.as_slice() else {
        panic!("two embedded guests: {:?}", embedded.guests);
    };
    assert_eq!(cargo.name, "Cargo");
    assert!(cargo.command);
    assert_eq!(cargo.source, SourceSpec::from(include_bytes!("../Cargo.toml").as_slice()));
    assert_eq!(cargo.grants, Some(Grants::all()));

    assert_eq!(readme.name, "README");
    assert!(!readme.command);
    assert_eq!(
        readme.source,
        SourceSpec::from(
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).as_slice()
        )
    );
    assert_eq!(readme.grants, Some(Grants::all()));

    // a `plugins` block with no `grants` runs its guests under all of them
    assert_eq!(
        embedded.plugins,
        Some(PluginsConfig {
            store: Some(PathBuf::from("store")),
            registries: None,
            paths: Vec::new(),
            grants: Grants::all(),
        })
    );

    // guest and plugin grants with expression-valued mount names
    let keyed = deployment_keys::manifest().into_manifest().expect("inline manifest");
    let [specify, mock, tool, pinned] = keyed.guests.as_slice() else {
        panic!("four guests: {:?}", keyed.guests);
    };
    assert_eq!(specify.name, "specify");
    assert!(specify.command);
    assert_eq!(specify.source, SourceSpec::from(include_bytes!("../Cargo.toml").as_slice()));
    assert_eq!(
        specify.grants,
        Some(
            Grants::none()
                .env(["SPECIFY_*"])
                .mounts(["store", "project"])
                .hosts(["api.example.com", "*.cdn.example.com"])
                .guests(["target:*"])
                .interfaces(["wasi:*", "omnia:otel"])
        )
    );

    assert_eq!(mock.name, "target:mock");
    assert!(!mock.command);
    assert_eq!(mock.source, SourceSpec::from(include_bytes!("runtime.rs").as_slice()));
    assert_eq!(mock.grants, Some(Grants::none()));

    // a `package` guest with a `digest` and a route list per trigger, named
    // by its reference; and a named package pinned in uppercase hex
    assert_eq!(tool.name, "acme:tool", "the reference without its version");
    assert_eq!(tool.grants, Some(Grants::all()));
    assert_eq!(tool.digest, Some(Digest::of(b"")), "the empty input's digest, as written");
    assert!(matches!(&tool.source, SourceSpec::Package(package) if package == "acme:tool@1.2.3"));
    assert_eq!(tool.routes.http, ["/", "/api"], "a macro-valued pattern lands as its value");
    assert_eq!(tool.routes.messaging, ["orders.>"]);
    assert_eq!(tool.routes.websocket, ["chat.*"]);

    assert_eq!(pinned.name, "pinned", "a `name:` overrides the reference");
    assert_eq!(pinned.digest, Some(Digest::of(b"")), "uppercase hex decodes to the same digest");
    assert!(matches!(&pinned.source, SourceSpec::Package(package) if package == "acme:tool@2.0.0"));

    assert_eq!(
        keyed.mounts,
        [
            Mount {
                name: "project".to_owned(),
                path: PathBuf::from("/workspace/project"),
                writable: true,
            },
            Mount {
                name: "store".to_owned(),
                path: PathBuf::from("/workspace/store"),
                writable: false,
            },
        ]
    );
    assert_eq!(keyed.env.inherit, ["SPECIFY_*", "HOME"]);
    assert_eq!(
        keyed.plugins,
        Some(PluginsConfig {
            store: Some(PathBuf::from("~/.app/store")),
            registries: Some(RegistryConfig::contents("default_registry = \"ghcr.io\"\n")),
            paths: vec!["store".to_owned()],
            grants: Grants::none().mounts(["project"]).writable_mounts(["store"]),
        }),
        "the store is carried as written; `~/` expands when the deployment builds"
    );

    // `manifest:` names a manifest file, read when the deployment starts
    assert!(
        matches!(manifest_file::manifest(), ManifestSource::Path(path) if path.ends_with("Cargo.toml"))
    );
}
