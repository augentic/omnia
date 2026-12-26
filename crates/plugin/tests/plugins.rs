//! End-to-end tests for the `omnia:plugins` host capability: a real
//! requester guest from `crates/test-programs` drives loads through omnia's
//! runtime against a deployment whose grant bounds what may be loaded — the
//! `[[guest]]` list it declares (from a staged file, embedded bytes, or a
//! wasm-pkg `local` registry), each loaded at boot or at its first use as
//! its source decides, the read-only mounts a path may lie beneath, and the
//! registries its `registries` routes a package to. The requester
//! asserts internally (handles, digests, dispatch answers, and every typed
//! failure and conflict); the host side declares the deployment and checks
//! the exit and the registry. Lifecycle scenarios the WASI surface cannot
//! reach (deregistration) and racing loads, whose interleaving a host caller
//! controls, drive [`PluginLoader`] host-side over the same runtime.

mod support;

use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use omnia::futures::future::BoxFuture;
use omnia::futures::poll;
use omnia::wasmtime::component::Val;
use omnia::wasmtime::{AsContext as _, Engine};
use omnia::{
    ChainCtx, CompileOptions, DeploymentBuilder, Digest, Error, ErrorKind, ExitStatus, Grants,
    GuestEntry, GuestId, LoadConflict, Location, Manifest, Mode, Mount, Plugin, PluginLoader as _,
    Plugins, RegistryConfig, RegistrySource, Runtime, RuntimeOptions,
};
use omnia_test::host::{Backends, Scratch, precompiled, scratch};
use omnia_wasi_otel::WasiOtel;

use self::support::{ADDRESS, Exchange, Loopback, METADATA, NAME, not_found, redirect};

// Every guest program in `crates/test-programs/programs/plugins` must have a
// matching test here; a new program without one fails to compile.
test_programs::foreach_plugins!();

const ECHOER_PACKAGE: &str = "test:echoer@1.0.0";

// the name the echoer package derives: its reference without the version
const ECHOER_NAME: &str = "test:echoer";

// the registry the `local` backend serves
const REGISTRY: &str = "registry.test";

// embedded pre-compiled bytes, so the requester loads at boot and the suite
// compiles each requester once
fn requester(wasm: &str) -> Manifest {
    let source = precompiled(wasm).expect("the requester precompiles");
    Manifest::new().guest(GuestEntry::new("requester", source).grants(Grants::all()).command())
}

// a path, so the requester loads only when the command drive first names it
fn path_requester(wasm: &str) -> Manifest {
    Manifest::new().guest(GuestEntry::new("requester", wasm).grants(Grants::all()).command())
}

fn declared(name: &str) -> Location {
    Location::Declared(name.to_owned())
}

// command mode; the loader host is assembly's, and the link seam is read
// off the components
async fn deployment(manifest: Manifest, args: &[&str]) -> Result<omnia::Deployment<Backends>> {
    let mut deployment = DeploymentBuilder::new()
        .manifest(manifest)
        .mode(Mode::Command)
        .args(args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
        .build::<Backends>()
        .await
        .context("building deployment")?;
    deployment.host::<WasiOtel>()?;
    Ok(deployment)
}

// over the declared policy: package sources fetch through the manifest's `registries`
async fn boot(manifest: Manifest, args: &[&str]) -> Result<Runtime<Backends>> {
    deployment(manifest, args)
        .await?
        .assemble(Backends::defaults().await)
        .await
        .context("assembling runtime")
}

async fn run(manifest: Manifest, args: &[&str]) -> Result<ExitStatus> {
    let runtime = boot(manifest, args).await?;
    let status = runtime.run_command().await;
    runtime.shutdown();
    status
}

// host-to-guest `ping` through the `Dispatcher`, from a server root
async fn invoke_ping(runtime: &Runtime<Backends>, target: &str, message: &str) -> Result<String> {
    invoke(runtime, "ping", target, message).await
}

async fn invoke(
    runtime: &Runtime<Backends>, function: &str, target: &str, message: &str,
) -> Result<String> {
    let results = runtime
        .dispatcher()
        .invoke(
            ChainCtx::server(),
            GuestId::from(target),
            Some("omnia-test:link/ops".to_owned()),
            function.to_owned(),
            vec![Val::String(target.to_owned()), Val::String(message.to_owned())],
        )
        .await
        .with_context(|| format!("dispatching {function} to `{target}`"))?;
    match results.into_iter().next() {
        Some(Val::String(answer)) => Ok(answer),
        other => bail!("{function} on `{target}` returned a non-string result: {other:?}"),
    }
}

// what the registry holds for a guest name
#[derive(Debug, PartialEq, Eq)]
enum Registered {
    Absent,
    /// Active, with the digest recorded at admission.
    Active(Digest),
}

fn recorded(runtime: &Runtime<Backends>, guest: &str) -> Registered {
    runtime
        .registry()
        .get(&GuestId::from(guest))
        .map_or(Registered::Absent, |entry| Registered::Active(entry.digest()))
}

fn digest_of(path: &str) -> Digest {
    Digest::of(&std::fs::read(path).unwrap_or_else(|error| panic!("reading {path}: {error}")))
}

fn stage_file(scratch: &Scratch, name: &str, wasm: &str) -> PathBuf {
    let target = scratch.path().join(name);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).expect("creating the staging directory");
    }
    std::fs::copy(wasm, &target).unwrap_or_else(|error| panic!("staging {name}: {error}"));
    target
}

// what `omnia compile` writes
fn precompile(scratch: &Scratch, name: &str, wasm: &str) -> PathBuf {
    let target = scratch.path().join(name);
    omnia::compile::compile(
        Path::new(wasm),
        Some(target.clone()),
        None,
        &CompileOptions::default(),
    )
    .unwrap_or_else(|error| panic!("compiling {wasm}: {error:#}"));
    target
}

// the file at `wasm` as the release `ECHOER_PACKAGE` of the `local` registry at `root`
fn stage_echoer(root: &Path, wasm: &str) {
    let bytes = std::fs::read(wasm).unwrap_or_else(|error| panic!("reading {wasm}: {error}"));
    support::stage(root, ECHOER_PACKAGE, bytes);
}

// routes every package to the `local` registry at `root`
fn local_registry_toml(root: &Path) -> String {
    format!("default_registry = \"{REGISTRY}\"\n\n{}", support::local(REGISTRY, root))
}

fn echoer_package() -> GuestEntry {
    GuestEntry::package(ECHOER_PACKAGE).grants(Grants::all())
}

// The declared path source: a path guest is absent until its first use —
// here the requester naming `plugin` — when the deployment admits the file
// it declared for that name and the registry records the bytes' digest. The
// requester is a path guest too, loaded when the command drive names it.
#[tokio::test]
async fn plugins_load() {
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER).grants(Grants::all()));
    let runtime = boot(manifest, &["declared", "plugin"]).await.expect("assembling runtime");
    assert_eq!(runtime.registry().len(), 0, "path guests are absent until their first use");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent);

    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        recorded(&runtime, "requester"),
        Registered::Active(digest_of(test_programs::PLUGINS_LOAD)),
        "the command drive loaded the requester"
    );
    assert_eq!(
        recorded(&runtime, "plugin"),
        Registered::Active(digest_of(test_programs::LINK_ECHOER)),
        "the load recorded the admitted bytes' digest"
    );
    runtime.shutdown();
}

// `omnia compile` output loads from a path once the entry pins the bytes —
// the requester at the command drive, the plugin at the declared load — and
// the registry records its bytes' digest the same way.
#[tokio::test]
async fn precompiled_sources() {
    let scratch = scratch();
    let requester_bin = precompile(&scratch, "requester.bin", test_programs::PLUGINS_LOAD);
    let plugin_bin = precompile(&scratch, "plugin.bin", test_programs::LINK_ECHOER);
    let requester_digest = digest_of(requester_bin.to_str().expect("a utf-8 path"));
    let digest = digest_of(plugin_bin.to_str().expect("a utf-8 path"));

    let manifest = Manifest::new()
        .guest(
            GuestEntry::new("requester", requester_bin)
                .grants(Grants::all())
                .digest(requester_digest)
                .command(),
        )
        .guest(GuestEntry::new("plugin", plugin_bin).grants(Grants::all()).digest(digest));
    let runtime = boot(manifest, &["declared", "plugin"]).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(recorded(&runtime, "requester"), Registered::Active(requester_digest));
    assert_eq!(
        recorded(&runtime, "plugin"),
        Registered::Active(digest),
        "the load recorded the compiled bytes' digest"
    );
    runtime.shutdown();
}

// What a pre-compiled artifact may load from follows from the source kind
// alone, no key: embedded bytes were in the process before any guest ran and
// load at boot; a path is read while guests run, so it loads only pinned
// (`precompiled_sources`) and is refused unpinned; a package admits raw wasm
// alone, however it hashes. The same artifact runs every row.
#[tokio::test]
async fn precompiled_by_source() {
    let scratch = scratch();
    let plugin_bin = precompile(&scratch, "plugin.bin", test_programs::LINK_ECHOER);
    let bytes = std::fs::read(&plugin_bin).expect("reading the compiled echoer");
    let pinned = Digest::of(&bytes);
    stage_echoer(scratch.path(), plugin_bin.to_str().expect("a utf-8 path"));

    let manifest = requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", bytes).grants(Grants::all()));
    let attested = pinned.to_string();
    let runtime =
        boot(manifest, &["declared", "plugin", &attested]).await.expect("assembling runtime");
    assert_eq!(
        recorded(&runtime, "plugin"),
        Registered::Active(pinned),
        "embedded pre-compiled bytes loaded at boot"
    );
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the declared load attested the boot guest's digest");
    runtime.shutdown();

    let rows = [
        (
            "unpinned path",
            GuestEntry::new("plugin", plugin_bin).grants(Grants::all()),
            "plugin",
            "unpinned",
            None,
        ),
        (
            "pinned package",
            echoer_package().digest(pinned),
            ECHOER_NAME,
            "a package admits raw wasm alone",
            Some(RegistryConfig::contents(local_registry_toml(scratch.path()))),
        ),
    ];
    for (row, entry, name, needle, registries) in rows {
        let mut manifest = requester(test_programs::PLUGINS_REFUSED).guest(entry);
        if let Some(registries) = registries {
            manifest = manifest.registries(registries);
        }
        let runtime = boot(manifest, &["declared", name, "invalid", needle])
            .await
            .expect("assembling runtime");
        let status = runtime.run_command().await.expect("deployment runs");
        assert_eq!(status, ExitStatus::SUCCESS, "row `{row}`: the requester's assertions held");
        assert_eq!(recorded(&runtime, name), Registered::Absent, "row `{row}`: nothing admitted");
        runtime.shutdown();
    }
}

// The declared arm reads a path entry's `source.path` at its first use —
// when the requester asks — so a guest holding a writable mount over that
// path chooses what the host is handed. Pre-compiled bytes it plants there
// are refused as unpinned, where the raw wasm it plants loads: the host
// compiles that itself. The host reads the planted artifact back, so it is
// the refusal that kept it out, not a copy that never landed.
#[tokio::test]
async fn plugins_plant() {
    let scratch = scratch();
    precompile(&scratch, "payload.bin", test_programs::LINK_ECHOER);
    stage_file(&scratch, "payload.wasm", test_programs::LINK_ECHOER);
    let planted = scratch.path().join("plugin.bin");

    let manifest = requester(test_programs::PLUGINS_PLANT)
        .guest(GuestEntry::new("plugin", planted.clone()).grants(Grants::all()))
        .mounts([scratch.mount(true)]);
    let runtime = boot(manifest, &["payload.bin", "plugin.bin", "invalid", "unpinned"])
        .await
        .expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent, "nothing was admitted");
    runtime.shutdown();
    let planted = std::fs::read(&planted).expect("the guest planted the artifact");
    assert!(Engine::detect_precompiled(&planted).is_some(), "what it planted is pre-compiled");

    let manifest = requester(test_programs::PLUGINS_PLANT)
        .guest(GuestEntry::new("plugin", scratch.path().join("plugin.wasm")).grants(Grants::all()))
        .mounts([scratch.mount(true)]);
    let runtime = boot(manifest, &["payload.wasm", "plugin.wasm", "loaded"])
        .await
        .expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        recorded(&runtime, "plugin"),
        Registered::Active(digest_of(test_programs::LINK_ECHOER)),
        "the planted raw wasm loaded"
    );
    runtime.shutdown();
}

// A package source is fetched at its first use from the registry the
// manifest's `registries` routes it to, and registers under its declared
// name — the reference without its version, never the reference itself.
#[tokio::test]
async fn declared_package() {
    let scratch = scratch();
    stage_echoer(scratch.path(), test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .guest(echoer_package())
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));

    let runtime = boot(manifest, &["declared", ECHOER_NAME]).await.expect("assembling runtime");
    assert_eq!(recorded(&runtime, ECHOER_NAME), Registered::Absent, "not fetched until used");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        recorded(&runtime, ECHOER_NAME),
        Registered::Active(digest_of(test_programs::LINK_ECHOER)),
        "the package registered under its declared name"
    );
    assert_eq!(recorded(&runtime, ECHOER_PACKAGE), Registered::Absent);
    runtime.shutdown();
}

// The failure matrix over declared names, one row per name the requester
// loads: the deployment declares (or does not declare) a name, and the wire
// carries the case and the cause. Nothing a row names is ever admitted.
#[tokio::test]
async fn plugins_refused() {
    let scratch = scratch();
    let junk = scratch.path().join("junk.wasm");
    std::fs::write(&junk, b"not a component").expect("staging junk");
    let absent = scratch.path().join("absent.wasm");
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .guest(GuestEntry::new("junk", junk).grants(Grants::all()))
        .guest(GuestEntry::new("absent", absent).grants(Grants::all()))
        // no `plugins` at all: nothing routes any package, and no store holds one
        .guest(echoer_package())
        // a guest declared under another name is still just a name
        .guest(GuestEntry::new("other", test_programs::LINK_ECHOER).grants(Grants::all()));

    let rows: [&[&str]; 4] = [
        &["declared", "junk", "invalid", "validating `junk`"],
        &["declared", "absent", "not-found", "reading"],
        &["declared", ECHOER_NAME, "not-found", "no registry routes `test:echoer@1.0.0`"],
        &["declared", "nonesuch", "not-found", "no guest `nonesuch` is declared"],
    ];
    let runtime = boot(manifest, &rows.join(&"--")).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    for name in ["junk", "absent", ECHOER_NAME, "nonesuch"] {
        assert_eq!(recorded(&runtime, name), Registered::Absent, "`{name}` was admitted");
    }
    runtime.shutdown();
}

// A path the requester names loads through the read-only mount it lies
// beneath — `.` for a bare relative path, a mount's name as its prefix
// otherwise — registers as its file stem, and records the bytes' digest.
#[tokio::test]
async fn mounted_path() {
    let scratch = scratch();
    stage_file(&scratch, "adapters/plugin.wasm", test_programs::LINK_ECHOER);
    let manifest =
        requester(test_programs::PLUGINS_LOAD).mounts([scratch.mount(false)]).plugin_paths(["."]);
    let runtime =
        boot(manifest, &["path", "./adapters/plugin.wasm"]).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        recorded(&runtime, "plugin"),
        Registered::Active(digest_of(test_programs::LINK_ECHOER)),
        "the load recorded the read bytes' digest under the file stem"
    );
    runtime.shutdown();

    let manifest = requester(test_programs::PLUGINS_LOAD)
        .mounts([scratch.mount_as("code", false)])
        .plugin_paths(["code"]);
    let status =
        run(manifest, &["path", "code/adapters/plugin.wasm"]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a named mount is addressed by its name");
}

#[tokio::test]
async fn unnamed_mount() {
    let (code, docs) = (scratch(), scratch());
    stage_file(&code, "docs/plugin.wasm", test_programs::LINK_ECHOER);
    stage_file(&docs, "plugin.wasm", test_programs::LINK_ECHOER);
    let manifest = |wasm| {
        requester(wasm).mounts([code.mount_as("code", false), docs.mount_as("code/docs", false)])
    };
    let detail = "mount `code/docs`, which the deployment does not name in `plugins.paths`";
    let rows: [&[&str]; 2] = [
        &["path", "code/docs/plugin.wasm", "denied", detail],
        &["path", "code/docs/absent.wasm", "denied", detail],
    ];
    let refused = manifest(test_programs::PLUGINS_REFUSED);
    for manifest in [
        refused.clone(),
        refused.clone().plugin_paths(std::iter::empty::<&str>()),
        refused.plugin_paths(["code"]),
    ] {
        let runtime = boot(manifest, &rows.join(&"--")).await.expect("assembling runtime");
        let status = runtime.run_command().await.expect("deployment runs");
        assert_eq!(status, ExitStatus::SUCCESS, "the selected mount is denied before file lookup");
        assert_eq!(runtime.registry().len(), 1, "only the requester loaded");
        runtime.shutdown();
    }

    let manifest = manifest(test_programs::PLUGINS_LOAD).plugin_paths(["code/docs"]);
    let status = run(manifest, &["path", "code/docs/plugin.wasm"]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "naming the selected mount allows the load");
}

// A path whose stem is an active guest attests it when the bytes are the
// same: the deployment booted the echoer from embedded bytes, and the
// requester names its file.
#[tokio::test]
async fn active_stem() {
    let scratch = scratch();
    stage_file(&scratch, "echoer.wasm", test_programs::LINK_ECHOER);
    let echoer = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("echoer", echoer).grants(Grants::all()))
        .mounts([scratch.mount(false)])
        .plugin_paths(["."]);
    let digest = digest_of(test_programs::LINK_ECHOER).to_string();
    let status = run(manifest, &["path", "echoer.wasm", &digest]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

// A path or package whose derived name the deployment declares is denied
// before anything is read, whether or not that guest has loaded: the name
// is bound by its entry alone, so a caller cannot seat other bytes under it
// for the declared load to attest. A package derives its name without the
// version, so another release of a declared package is denied the same.
#[tokio::test]
async fn squatted_name() {
    let scratch = scratch();
    scratch.write("plugin.wasm", changed_echoer(b"squatter"));
    stage_echoer(scratch.path(), test_programs::LINK_ECHOER);

    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER).grants(Grants::all()))
        .guest(GuestEntry::new(ECHOER_NAME, test_programs::LINK_ECHOER).grants(Grants::all()))
        .mounts([scratch.mount(false)])
        .plugin_paths(["."])
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    let rows: [&[&str]; 3] = [
        &["path", "plugin.wasm", "denied", "declares"],
        &["release", ECHOER_PACKAGE, "denied", "declares"],
        &["release", "test:echoer@9.9.9", "denied", "declares"],
    ];
    let runtime = boot(manifest, &rows.join(&"--")).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(runtime.registry().len(), 1, "only the requester loaded");
    runtime.shutdown();
}

// A package the requester names is fetched from the registry the
// deployment's `registries` routes it to, and registers as its reference
// without the version.
#[tokio::test]
async fn named_package() {
    let scratch = scratch();
    stage_echoer(scratch.path(), test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    let runtime = boot(manifest, &["release", ECHOER_PACKAGE]).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        recorded(&runtime, ECHOER_NAME),
        Registered::Active(digest_of(test_programs::LINK_ECHOER)),
        "the package registered under its unversioned reference"
    );
    assert_eq!(recorded(&runtime, ECHOER_PACKAGE), Registered::Absent);
    runtime.shutdown();
}

// The failure matrix over requester-named locations, one row per load of a
// single requester, over a deployment mounting the scratch directory
// read-only as `.`: a path that escapes or is not plain (the mount itself, a
// `.` or empty segment, a backslash), a missing file, junk, a pre-compiled
// artifact, and a malformed or missed pin. Nothing a row names is ever
// admitted — the requester stays the registry's one guest.
#[tokio::test]
async fn named_locations() {
    let scratch = scratch();
    stage_file(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    scratch.write("junk.wasm", b"not a component");
    precompile(&scratch, "native.bin", test_programs::LINK_ECHOER);
    let other = Digest::of(b"other bytes").to_string();
    let hex = other.strip_prefix("sha256:").expect("a sha256 digest");
    // an uppercase pin parses, so it misses as the lowercase one does
    let shouted = format!("sha256:{}", hex.to_ascii_uppercase());
    let missed = format!("found={} current=none", digest_of(test_programs::LINK_ECHOER));
    let sha512 = format!("sha512:{hex}");
    let not_hex = format!("sha256:{}", "zz".repeat(32));
    // 64 bytes but 32 characters, so only the hex check refuses it
    let not_ascii = format!("sha256:{}", "é".repeat(32));

    let rows: [&[&str]; 15] = [
        &["path", "../plugin.wasm", "invalid", "plain relative path"],
        &["path", "/etc/passwd", "invalid", "plain relative path"],
        &["path", ".", "invalid", "plain relative path"],
        &["path", "././plugin.wasm", "invalid", "plain relative path"],
        &["path", "adapters//plugin.wasm", "invalid", "plain relative path"],
        &["path", "adapters\\plugin.wasm", "invalid", "plain relative path"],
        &["path", "absent.wasm", "not-found", "reading component"],
        &["path", "junk.wasm", "invalid", "validating `junk`"],
        &["path", "native.bin", "invalid", "admits raw wasm alone"],
        &["path", "plugin.wasm", "invalid", "digest `sha256:zz`", "sha256:zz"],
        &["path", "plugin.wasm", "conflict", &missed, &other],
        &["path", "plugin.wasm", "conflict", &missed, &shouted],
        &["path", "plugin.wasm", "invalid", "is not `sha256:<hex>`", &sha512],
        &["path", "plugin.wasm", "invalid", "is not 64 hex characters", &not_hex],
        &["path", "plugin.wasm", "invalid", "is not 64 hex characters", &not_ascii],
    ];
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .mounts([scratch.mount(false)])
        .plugin_paths(["."]);
    let runtime = boot(manifest, &rows.join(&"--")).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(runtime.registry().len(), 1, "nothing was admitted");
    runtime.shutdown();

    // A stem active under other bytes, where no entry declares the name: the
    // echoer booted from embedded bytes, and the file planted under its name
    // conflicts rather than re-binding it (the same bytes would attest —
    // `active_stem`).
    let impostor = changed_echoer(b"impostor");
    scratch.write("echoer.wasm", &impostor);
    let echoer = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .guest(GuestEntry::new("echoer", echoer).grants(Grants::all()))
        .mounts([scratch.mount(false)])
        .plugin_paths(["."]);
    let active = format!(
        "found={} current={}",
        Digest::of(&impostor),
        digest_of(test_programs::LINK_ECHOER)
    );
    let row = ["path", "echoer.wasm", "conflict", &active];
    let runtime = boot(manifest, &row).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(runtime.registry().len(), 2, "nothing was admitted beside the two guests");
    runtime.shutdown();

    // With no mount at all, no path resolves.
    let manifest = requester(test_programs::PLUGINS_REFUSED);
    let status = run(manifest, &["path", "plugin.wasm", "not-found", "beneath no mount"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

// A component beneath a writable mount never loads, whether the mount is
// `.` or the path names it: what the guest can write, it cannot run. The
// denial names the mount and is reached before the file is read.
#[tokio::test]
async fn writable_mount() {
    let scratch = scratch();
    stage_file(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_REFUSED).mounts([scratch.mount(true)]);
    let status = run(manifest, &["path", "plugin.wasm", "denied", "writable mount `.`"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a writable `.` serves no load");

    let code = omnia_test::host::scratch();
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .mounts([code.mount(false), scratch.mount_as("out", true)]);
    let status = run(manifest, &["path", "out/plugin.wasm", "denied", "writable mount `out`"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a writable mount named by prefix serves no load");

    let manifest = requester(test_programs::PLUGINS_REFUSED).mounts([code.mount_as("code", false)]);
    let overridden = manifest.clone().mounts([scratch.mount_as("code", true)]);
    for (manifest, entry, expected) in
        [(overridden, "code", "names a writable mount"), (manifest, "co*", "names no mount")]
    {
        let Err(error) = boot(manifest.plugin_paths([entry]), &[]).await else {
            panic!("invalid path mount `{entry}` is refused at startup");
        };
        let detail = format!("{error:#}");
        assert!(
            detail.contains(&format!("`plugins.paths` entry `{entry}` {expected}")),
            "{detail}"
        );
    }
}

// A loading guest whose grants reach the writable `.` read-only still loads
// nothing beneath it: another guest can write there, so the deployment's
// write flag decides, not the loading guest's reach.
#[tokio::test]
async fn read_only_grant_of_writable_mount() {
    let scratch = scratch();
    stage_file(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    let source = precompiled(test_programs::PLUGINS_REFUSED).expect("the requester precompiles");
    let grants = Grants::none().mounts(["."]).guests(["plugin"]).interfaces(["*"]);
    let manifest = Manifest::new()
        .guest(GuestEntry::new("requester", source).command().grants(grants))
        .mounts([scratch.mount(true)]);
    let status = run(manifest, &["path", "plugin.wasm", "denied", "writable mount `.`"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a writable `.` reached read-only serves no load");
}

// A link beneath a read-only mount that leads outside it is denied by the
// directory the mount opened, so nothing outside the grant is read.
#[cfg(unix)]
#[tokio::test]
async fn escaping_link() {
    let scratch = scratch();
    let outside = omnia_test::host::scratch();
    let target = stage_file(&outside, "plugin.wasm", test_programs::LINK_ECHOER);
    std::os::unix::fs::symlink(&target, scratch.path().join("plugin.wasm"))
        .expect("linking outside the mount");

    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .mounts([scratch.mount(false)])
        .plugin_paths(["."]);
    let runtime = boot(manifest, &["path", "plugin.wasm", "denied", "led outside"])
        .await
        .expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent, "nothing was admitted");
    runtime.shutdown();
}

// A writable mount beneath a read-only mount's directory refuses at
// assembly, naming both: written through one view, a component would load
// through the other. The mount registry owns every other overlap
// (`crates/test/tests/mount.rs`).
#[tokio::test]
async fn overlapping_mounts() {
    let scratch = scratch();
    std::fs::create_dir(scratch.path().join("out")).expect("creating out");
    let out = omnia::Mount {
        name: "out".to_owned(),
        path: scratch.path().join("out"),
        writable: true,
    };

    let manifest = path_requester(test_programs::PLUGINS_LOAD).mounts([scratch.mount(false), out]);
    let Err(error) = boot(manifest.clone().plugin_paths(["."]), &[]).await else {
        panic!("the overlap is refused");
    };
    let detail = format!("{error:#}");
    assert!(detail.contains("writable mount `out`"), "{detail}");
    assert!(detail.contains("read-only mount `.`"), "{detail}");

    let runtime = boot(manifest, &[]).await.expect("the unnamed mount can contain writable state");
    runtime.shutdown();
}

// Malformed `registries` TOML fails assembly, not the first load.
#[tokio::test]
async fn malformed_registries() {
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .registries(RegistryConfig::contents("[namespace_registries"));
    let Err(error) = boot(manifest, &[]).await else {
        panic!("malformed TOML is refused");
    };
    let detail = format!("{error:#}");
    assert!(detail.contains("`registries` configuration"), "{detail}");
}

// The registry a load names is held to the loading guest's `hosts` before
// anything is fetched, and so is every hop its fetch makes. Each is held on
// the port it dials: a registry named without one on its scheme's, 443 for
// `registry.test`. A malformed one is invalid whether or not the grants list
// hosts, and `*` reaches no address however it is spelled.
#[tokio::test]
async fn endpoint_hosts() {
    let scratch = scratch();
    stage_echoer(scratch.path(), test_programs::LINK_ECHOER);
    let loopback = Loopback::serve().await;
    let registries =
        RegistryConfig::contents(support::local(REGISTRY, scratch.path()) + &loopback.toml());
    let requester = |wasm: &str, grants: Grants| {
        let source = precompiled(wasm).expect("the requester precompiles");
        let entry = GuestEntry::new("requester", source).command().grants(grants);
        Manifest::new().guest(entry).registries(registries.clone())
    };

    for entry in ["registry.test", "registry.test:443"] {
        let manifest = requester(test_programs::PLUGINS_LOAD, Grants::all().hosts([entry]));
        let status = run(manifest, &["release@registry.test", ECHOER_PACKAGE])
            .await
            .expect("deployment runs");
        assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions held under `{entry}`");
    }

    let outside: &[&str] =
        &["release@other.test", ECHOER_PACKAGE, "denied", "registry `other.test` is a host"];
    let malformed: &[&str] =
        &["release@bad name", ECHOER_PACKAGE, "invalid", "registry `bad name` is not a valid name"];
    let bad_port: &[&str] = &[
        "release@registry.test:65536",
        ECHOER_PACKAGE,
        "invalid",
        "registry `registry.test:65536` is not a valid name",
    ];
    let address: &[&str] =
        &["release@127.0.0.1.", ECHOER_PACKAGE, "denied", "registry `127.0.0.1.` is a host"];
    let implicit: &[&str] =
        &["release@registry.test", ECHOER_PACKAGE, "denied", "registry `registry.test` is a host"];
    for (grants, rows) in [
        (Grants::all().hosts(["registry.test"]), vec![outside, malformed, bad_port]),
        (Grants::all().hosts(["registry.test:8443"]), vec![implicit]),
        (Grants::all(), vec![malformed, bad_port]),
        (Grants::all().hosts(["*"]), vec![address]),
    ] {
        let manifest = requester(test_programs::PLUGINS_REFUSED, grants);
        let status = run(manifest, &rows.join(&"--")).await.expect("deployment runs");
        assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    }

    // a grant of another port of the loopback's name refuses it before any request
    let release = format!("release@{}", loopback.name());
    let refusal = format!("registry `{}` is a host", loopback.name());
    let manifest =
        requester(test_programs::PLUGINS_REFUSED, Grants::all().hosts([format!("{NAME}:1")]));
    let row = [release.as_str(), ECHOER_PACKAGE, "denied", refusal.as_str()];
    let status = run(manifest, &row).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    loopback.finish();

    // the loopback redirects the layer to its address, a hop the grants refuse
    let echoer = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let layer = format!("/v2/test/echoer/blobs/{}", Digest::of(&echoer));
    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, "/v2/test/echoer/manifests/1.0.0", support::manifest(&echoer)),
        Exchange::new(NAME, layer, redirect(&loopback.url(ADDRESS, "/layer"))),
    ]);
    let manifest = requester(test_programs::PLUGINS_REFUSED, Grants::all().hosts([NAME]));
    let leads = format!("leads to `{}`", loopback.authority(ADDRESS));
    let row = [release.as_str(), ECHOER_PACKAGE, "denied", leads.as_str()];
    let status = run(manifest, &row).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    loopback.finish();
}

// Plugin without link: the requester imports no `ops`, loads a host-only
// handler and `noseam`, a component that exports no `ops`, and exits. The
// host then drives the handler through the Dispatcher. Admission does not
// require a linked export. The requester is the CLI's `run <component>`
// shape: the file is read at startup, so it loads at boot under its stem and
// is the sole exporter, and attests itself when it loads its own name. The
// assembled runtime already carries the loader, so a second install refuses.
// Invalid grants are refused before that check. A link call to `noseam` fails
// at the call site (`unlinked_target`).
#[tokio::test]
async fn plugins_host_only() {
    let manifest = Manifest::from_wasm(test_programs::PLUGINS_HOST_ONLY)
        .expect("the component is read")
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER).grants(Grants::all()))
        .guest(GuestEntry::new("noseam", test_programs::LINK_FULL).grants(Grants::all()));
    let own = digest_of(test_programs::PLUGINS_HOST_ONLY);
    let runtime =
        boot(manifest, &["plugins_host_only", &own.to_string()]).await.expect("assembling runtime");
    assert_eq!(
        recorded(&runtime, "plugins_host_only"),
        Registered::Active(own),
        "the requester loaded at boot under its file stem"
    );
    let error = Plugins::install(&runtime, Grants::none().mounts(["dta"]), &[])
        .expect_err("the grants name a mount the deployment lacks");
    assert!(format!("{error:#}").contains("`mounts` entry `dta`"), "{error:#}");
    let error =
        Plugins::install(&runtime, Grants::all(), &[]).expect_err("the loader is installed once");
    assert!(format!("{error:#}").contains("installs exactly once"), "{error:#}");

    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's load held");
    assert_ne!(
        recorded(&runtime, "plugin"),
        Registered::Absent,
        "the host-only handler is registered"
    );
    assert_ne!(
        recorded(&runtime, "noseam"),
        Registered::Absent,
        "a component with no `ops` export is admitted"
    );

    let answer = invoke_ping(&runtime, "plugin", "hi").await.expect("host dispatch");
    assert_eq!(answer, "plugin pong: hi");
    runtime.shutdown();
}

// The requester's grants reach one of the deployment's two read-only mounts,
// and every guest it loads but the declared `secret`. `[plugins.grants]`
// reaches both mounts and the `omnia-test:` packages, so only the requester's
// grants refuse the linked `full`.
#[tokio::test]
async fn plugins_grants() {
    let (store, vault) = (scratch(), scratch());
    stage_file(&store, "tool.wasm", test_programs::LINK_ECHOER);
    stage_file(&store, "full.wasm", test_programs::LINK_FULL);
    stage_file(&vault, "tool.wasm", test_programs::LINK_ECHOER);
    let requester = Grants::none()
        .mounts(["store"])
        .guests(["plugin", "tool", "full"])
        .interfaces(["wasi:*", "omnia:otel", "omnia:plugins"]);
    let loaded = Grants::none()
        .mounts(["store", "vault"])
        .guests(["plugin"])
        .interfaces(["wasi:*", "omnia-test:*"]);

    let manifest = Manifest::new()
        .guest(
            GuestEntry::new("requester", test_programs::PLUGINS_GRANTS).command().grants(requester),
        )
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER).grants(Grants::all()))
        .guest(GuestEntry::new("secret", test_programs::LINK_ECHOER).grants(Grants::all()))
        .mounts([store.mount_as("store", false), vault.mount_as("vault", false)])
        .plugin_paths(["store", "vault"])
        .plugin_grants(loaded);
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");

    let grants = |guest: &str| {
        runtime.registry().get(&GuestId::from(guest)).map(|entry| Grants::clone(entry.grants()))
    };
    assert_eq!(grants("plugin"), Some(Grants::all()), "a declared guest keeps its own grants");
    assert_eq!(grants("secret"), None, "the denied guest was not loaded");
    assert_eq!(
        grants("tool"),
        Some(Grants::none().mounts(["store"]).guests(["plugin"]).interfaces(["wasi:*"])),
        "a guest loaded by path runs under `[plugins.grants]` within the requester's"
    );
    assert_eq!(grants("full"), None, "the refused component was not admitted");
    runtime.shutdown();
}

// A guest loaded by path writes `data` only where its loader's grants and
// `[plugins.grants]` both ask. The requester calls `ping` alone, so the host
// dispatches the `ping-async` that tries the write.
#[tokio::test]
async fn plugins_writer() {
    let source = precompiled(test_programs::PLUGINS_LOAD).expect("the requester precompiles");
    let grants = |writes: bool| {
        let grants = Grants::none().mounts(["code"]).guests(["writer"]).interfaces(["*"]);
        if writes { grants.writable_mounts(["data"]) } else { grants.mounts(["data"]) }
    };

    let asks = [(true, true, "wrote"), (true, false, "refused"), (false, true, "refused")];
    for (loader, plugins, outcome) in asks {
        let (code, data) = (scratch(), scratch());
        stage_file(&code, "writer.wasm", test_programs::PLUGINS_WRITER);
        data.write("seed.txt", "hello");
        let requester =
            GuestEntry::new("requester", source.clone()).command().grants(grants(loader));
        let manifest = Manifest::new()
            .guest(requester)
            .mounts([code.mount_as("code", false), data.mount_as("data", true)])
            .plugin_paths(["code"])
            .plugin_grants(grants(plugins));
        let runtime =
            boot(manifest, &["path", "code/writer.wasm"]).await.expect("assembling runtime");
        let status = runtime.run_command().await.expect("deployment runs");
        assert_eq!(status, ExitStatus::SUCCESS, "the requester loaded the guest");

        let answer = invoke(&runtime, "ping-async", "writer", "hi").await.expect("host dispatch");
        assert_eq!(answer, format!("writer {outcome}: hi"), "loader {loader}, plugins {plugins}");
        let written = (outcome == "wrote").then_some(&b"hi"[..]);
        assert_eq!(data.read("out.txt").as_deref(), written, "loader {loader}, plugins {plugins}");
        runtime.shutdown();
    }
}

#[tokio::test]
async fn plugins_reload_with_other_grants() {
    let (code, first, second) = (scratch(), scratch(), scratch());
    stage_file(&code, "reporter.wasm", test_programs::PLUGINS_RELOAD_WITH_OTHER_GRANTS);
    let source = precompiled(test_programs::PLUGINS_LOAD).expect("the requester precompiles");
    let grants =
        |mount| Grants::none().mounts(["code", mount]).guests(["reporter"]).interfaces(["*"]);
    let manifest = Manifest::new()
        .guest(GuestEntry::new("first", source.clone()).command().grants(grants("first")))
        .guest(GuestEntry::new("second", source).grants(grants("second")))
        .mounts([
            code.mount_as("code", false),
            first.mount_as("first", false),
            second.mount_as("second", false),
        ])
        .plugin_paths(["code"]);
    let runtime =
        boot(manifest, &["path", "code/reporter.wasm"]).await.expect("assembling runtime");
    let plugins = runtime.extensions().get::<Plugins>().expect("the loader is installed");
    for (caller, expected) in [("first", "code first"), ("second", "code second")] {
        let guest = runtime.guest(&GuestId::from(caller)).await.expect("the caller is registered");
        let (grants, mounts) = runtime
            .lease(guest)
            .await
            .invoke(async |entered, _, _| {
                let store = entered.as_context();
                (store.data().grants(), store.data().mounts())
            })
            .await
            .expect("entering the loading guest");
        plugins
            .load(Location::Path("code/reporter.wasm".to_owned()), None, &grants, &mounts)
            .await
            .expect("loading under the caller's grants")
            .expect("no conflict");
        let names = invoke_ping(&runtime, "reporter", "").await.expect("reporting preopens");
        assert_eq!(names, expected, "the registration has {caller}'s mounts");
        runtime.deregister(&GuestId::from("reporter")).expect("deregistering the reporter");
    }
    runtime.shutdown();
}

// Appending a custom section changes a component's bytes, and digest,
// without changing its behavior. Single-byte LEB128 sizes, so keep it short.
fn custom_section(payload: &[u8]) -> Vec<u8> {
    let name = b"omnia-test";
    let mut body = vec![u8::try_from(name.len()).expect("short name")];
    body.extend_from_slice(name);
    body.extend_from_slice(payload);
    let mut section = vec![0x00, u8::try_from(body.len()).expect("short section")];
    section.extend_from_slice(&body);
    section
}

// same behavior, new digest
fn changed_echoer(payload: &[u8]) -> Vec<u8> {
    let mut changed = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    changed.extend_from_slice(&custom_section(payload));
    changed
}

// Host-side loads over the same runtime the guests drive: deregistration is
// host authority, so the WASI surface cannot reach this scenario. A path
// source is read fresh on every admission, so the re-load binds the freshly
// staged bytes and records their digest. A declared digest outlives any one
// registration: once its staged file changes, a re-load fails rather than
// binding the name to new bytes.
#[tokio::test]
async fn reload_after_deregister() {
    let scratch = scratch();
    let staged = stage_file(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    let pin = stage_file(&scratch, "pinned.wasm", test_programs::LINK_ECHOER);
    // The requester guest is manifest ballast: these loads are host-driven.
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", staged.clone()).grants(Grants::all()))
        .guest(
            GuestEntry::new("pinned", pin.clone())
                .grants(Grants::all())
                .digest(digest_of(test_programs::LINK_ECHOER)),
        );
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");

    let first =
        runtime.load(declared("plugin"), None).await.expect("first load").expect("no conflict");
    runtime.deregister(first.id()).expect("deregistering the loaded plugin");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent);

    let changed = changed_echoer(b"reload");
    std::fs::write(&staged, &changed).expect("re-staging");
    let fresh =
        runtime.load(declared("plugin"), None).await.expect("re-load").expect("no conflict");
    assert_ne!(fresh.digest(), first.digest(), "the re-load bound fresh bytes");
    assert_eq!(fresh.digest(), Digest::of(&changed));
    assert_eq!(recorded(&runtime, "plugin"), Registered::Active(fresh.digest()));

    // a pinned entry loads while its file holds the pinned bytes
    let first = runtime
        .load(declared("pinned"), None)
        .await
        .expect("the pinned bytes load")
        .expect("no conflict");
    runtime.deregister(first.id()).expect("deregistering the loaded plugin");
    std::fs::write(&pin, changed_echoer(b"pinned")).expect("re-staging");

    let stale =
        runtime.load(declared("pinned"), None).await.expect_err("the staged bytes miss the pin");
    assert!(
        stale.kind() == ErrorKind::Invalid && stale.to_string().contains("not its declared digest"),
        "{stale:?}"
    );
    assert_eq!(recorded(&runtime, "pinned"), Registered::Absent, "nothing was admitted");
    runtime.shutdown();
}

// Two callers load one path at once, then two paths of one stem: the same
// bytes attest the registration the first seat made, and other bytes answer
// a conflict naming it, whichever load seats first.
#[tokio::test(flavor = "multi_thread")]
async fn racing_paths() {
    let scratch = scratch();
    stage_file(&scratch, "a/plugin.wasm", test_programs::LINK_ECHOER);
    scratch.write("b/plugin.wasm", changed_echoer(b"racing"));
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .mounts([scratch.mount(false)])
        .plugin_paths(["."]);
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");

    let [first, second] = race(&runtime, ["./a/plugin.wasm", "./a/plugin.wasm"]).await;
    let first = first.expect("the first load runs").expect("the first load attests");
    let second = second.expect("the racing load runs").expect("the racing load attests");
    assert_eq!(first.digest(), digest_of(test_programs::LINK_ECHOER));
    assert_eq!(second.digest(), first.digest(), "both loads attest one registration");
    runtime.deregister(first.id()).expect("deregistering the loaded plugin");

    let mut seated = Vec::new();
    let mut conflicts = Vec::new();
    for load in race(&runtime, ["./a/plugin.wasm", "./b/plugin.wasm"]).await {
        match load.expect("each load runs") {
            Ok(plugin) => seated.push(plugin),
            Err(conflict) => conflicts.push(conflict),
        }
    }
    let ([winner], [conflict]) = (seated.as_slice(), conflicts.as_slice()) else {
        panic!("one load seats and the other conflicts: {seated:?}, {conflicts:?}");
    };
    assert_eq!(conflict.current().map(Plugin::digest), Some(winner.digest()));
    assert_ne!(conflict.found(), winner.digest(), "the conflict names the other bytes");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Active(winner.digest()));
    runtime.shutdown();
}

// loads `paths` at once, each from a task of its own
async fn race(
    runtime: &Runtime<Backends>, paths: [&str; 2],
) -> [Result<Result<Plugin, LoadConflict>, Error>; 2] {
    let [first, second] = paths.map(|path| {
        let runtime = runtime.clone();
        let from = Location::Path(path.to_owned());
        tokio::spawn(async move { runtime.load(from, None).await })
    });
    [first.await.expect("the first completes"), second.await.expect("the second completes")]
}

// the file the deployment's store keeps the echoer package under
const ECHOER_STORED: &str = "test_echoer@1.0.0.wasm";

fn store_root(scratch: &Scratch) -> PathBuf {
    scratch.path().join("store")
}

// The store is where loaded code comes from, so it is refused beneath a
// writable mount at assembly — whether the directory exists yet or not,
// since a guest could create it through the mount. A relative store is
// placed against the current directory rather than refused for its absent
// parent; the refusal fires at build, so nothing is written there.
#[tokio::test]
async fn writable_store() {
    let scratch = scratch();
    let present = scratch.path().join("present");
    std::fs::create_dir_all(&present).expect("creating the present store");
    let absent = scratch.path().join("missing").join("store");
    let cwd = Mount {
        name: ".".to_owned(),
        path: std::env::current_dir().expect("a current directory"),
        writable: true,
    };

    for (store, mount) in [
        (present, scratch.mount(true)),
        (absent, scratch.mount(true)),
        (PathBuf::from("omnia-no-such-store/store"), cwd),
    ] {
        let manifest = path_requester(test_programs::PLUGINS_LOAD).store(&store).mounts([mount]);
        let Err(error) = deployment(manifest, &["declared", "requester"]).await else {
            panic!("a store beneath a writable mount at {} is refused", store.display());
        };
        let message = format!("{error:#}");
        assert!(
            message.contains("beneath the writable mount `.`")
                && message.contains(&store.display().to_string()),
            "refusal names the mount and the store: {message}"
        );
    }

    // beside the mount, or beneath a read-only one, it stands
    let beside = store_root(&scratch);
    let manifest =
        path_requester(test_programs::PLUGINS_LOAD).store(&beside).mounts([scratch.mount(false)]);
    assert!(
        deployment(manifest, &["declared", "requester"]).await.is_ok(),
        "a read-only mount is fine"
    );
}

// A manifest file's relative paths resolve against its own directory, and
// an unnamed guest is named by its file's stem or its package reference
// without the version. The test process runs elsewhere, so the requester
// loading, the package routing through `registries.path`, and the release
// landing in `store` each prove one resolution.
#[tokio::test]
async fn manifest_file() {
    let scratch = scratch();
    stage_file(&scratch, "requester.wasm", test_programs::PLUGINS_LOAD);
    let registry = scratch.path().join("registry");
    stage_echoer(&registry, test_programs::LINK_ECHOER);
    scratch.write("wasm-pkg.toml", local_registry_toml(&registry));
    std::fs::create_dir(scratch.path().join("code")).expect("creating the mount");
    scratch.write(
        "omnia.toml",
        format!(
            "[[guest]]\nsource.path = \"requester.wasm\"\ncommand = true\ngrants = \"all\"\n\n\
             [[guest]]\nsource.package = \"{ECHOER_PACKAGE}\"\ngrants = \"all\"\n\n\
             [[mount]]\nname = \"code\"\npath = \"code\"\n\n\
             [plugins]\nstore = \"store\"\nregistries.path = \"wasm-pkg.toml\"\npaths = [\"code\"]\n"
        ),
    );

    let manifest = Manifest::load(scratch.path().join("omnia.toml")).expect("the manifest loads");
    let names: Vec<_> = manifest.guests.iter().map(|guest| guest.name.as_str()).collect();
    assert_eq!(names, ["requester", ECHOER_NAME]);
    assert_eq!(manifest.mounts[0].path, scratch.path().join("code"));
    assert!(!manifest.mounts[0].writable, "a mount is read-only unless it says otherwise");
    assert_eq!(manifest.plugins.as_ref().expect("plugins table").paths, ["code"]);

    let status = run(manifest, &["declared", ECHOER_NAME]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    let stored = std::fs::read(store_root(&scratch).join(ECHOER_STORED));
    assert_eq!(
        Digest::of(&stored.expect("the release was written")),
        digest_of(test_programs::LINK_ECHOER),
        "the store resolved beside the manifest"
    );
}

// A leading `~/` on the store or a mount is the operator's home: a manifest
// file leaves it alone, and it expands against `$HOME` when the deployment
// builds — here overlaid onto the scratch directory, so the release staged
// beneath it is what loads.
#[tokio::test]
async fn home_relative_store() {
    let scratch = scratch();
    let store = store_root(&scratch);
    std::fs::create_dir_all(&store).expect("creating the store");
    std::fs::copy(test_programs::LINK_ECHOER, store.join(ECHOER_STORED))
        .expect("copying the release into the store");
    std::fs::create_dir_all(scratch.path().join("work")).expect("creating the mount");

    // SAFETY: nextest runs each test in a process of its own, so no other
    // thread reads the environment while it is written.
    #[expect(unsafe_code, reason = "the operator's home is the process environment's")]
    unsafe {
        std::env::set_var("HOME", scratch.path());
    }

    scratch.write(
        "deploy/omnia.toml",
        format!(
            "[[guest]]\nname = \"requester\"\nsource.path = {:?}\ncommand = true\ngrants = \"all\"\n\n\
             [[mount]]\nname = \"work\"\npath = \"~/work\"\n\n\
             [plugins]\nstore = \"~/store\"\n",
            test_programs::PLUGINS_LOAD
        ),
    );
    let manifest =
        Manifest::load(scratch.path().join("deploy/omnia.toml")).expect("the manifest loads");
    assert_eq!(manifest.mounts[0].path, PathBuf::from("~/work"), "left for the home to expand");
    assert_eq!(
        manifest.plugins.as_ref().and_then(|plugins| plugins.store.as_deref()),
        Some(Path::new("~/store")),
        "left for the home to expand"
    );
    let deployment =
        deployment(manifest, &["release", ECHOER_PACKAGE]).await.expect("building deployment");
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let work =
        runtime.mounts().entries().iter().find(|mount| mount.name == "work").expect("the mount");
    assert_eq!(
        work.host_path.canonicalize().expect("the mount exists"),
        scratch.path().join("work").canonicalize().expect("the directory exists"),
        "the mount expanded against the overlaid home"
    );
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the release under the expanded store loaded");
    runtime.shutdown();
}

// `RegistrySource` stays the seam an embedder fills: a source of its own is
// reached exactly as the built-in client is, and the requester's two racing
// loads of the declared package acquire it once.
#[tokio::test]
async fn custom_registry_trait() {
    let source = Faulting::default();
    let manifest = requester(test_programs::PLUGINS_LOAD).guest(echoer_package());
    let mut deployment =
        deployment(manifest, &["declared", ECHOER_NAME]).await.expect("building deployment");
    deployment.registry_source(source.clone());
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(source.asked(), [ECHOER_PACKAGE], "the racing loads acquired the package once");
    runtime.shutdown();
}

// Each case a registry source reports reaches an SDK requester under its
// own name, and a release that misses the load's pin as the conflict naming
// the bytes found.
// The faulting source also never answers one package. Run as a command, the
// guest receives `unavailable` within the package timeout, which is set low
// here. Without the cap the run never ends, so the test bounds its own wait.
#[tokio::test]
async fn plugins_error_codes() {
    const LIMIT: Duration = Duration::from_millis(200);

    let echoer = digest_of(test_programs::LINK_ECHOER).to_string();
    let source = Faulting::default();
    let mut deployment = DeploymentBuilder::new()
        .manifest(requester(test_programs::PLUGINS_ERROR_CODES))
        .mode(Mode::Command)
        .args(vec![echoer])
        .options(RuntimeOptions {
            package_timeout: LIMIT,
            ..RuntimeOptions::default()
        })
        .build::<Backends>()
        .await
        .expect("building deployment");
    deployment.host::<WasiOtel>().expect("linking otel");
    deployment.registry_source(source.clone());
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let status = tokio::time::timeout(Duration::from_secs(15), runtime.run_command())
        .await
        .expect("the load ended within its own wait")
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        source.asked(),
        [
            "fault:not-found@1.0.0",
            "fault:denied@1.0.0",
            "fault:invalid@1.0.0",
            "fault:unsupported@1.0.0",
            "fault:unavailable@1.0.0",
            "fault:hang@1.0.0",
            ECHOER_PACKAGE,
        ]
    );
    runtime.shutdown();
}

// A registry source scripted per package: `fault:<case>@1.0.0` fails with
// that case, whose detail is the case's name, `fault:hang@1.0.0` never
// answers, `fault:panic@1.0.0` panics, and the echoer package serves the
// echoer. It records every package it is asked for, then yields before it
// answers, so a load racing another arrives while the first acquires.
#[derive(Clone, Default)]
struct Faulting {
    asked: Arc<Mutex<Vec<String>>>,
}

impl Faulting {
    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("the record is whole").clone()
    }
}

impl RegistrySource for Faulting {
    fn acquire<'a>(
        &'a self, package: &'a str, endpoint: Option<&'a str>, _grants: &'a Grants,
    ) -> BoxFuture<'a, Result<Vec<u8>, Error>> {
        Box::pin(async move {
            assert_eq!(endpoint, None, "the loads name no registry");
            self.asked.lock().expect("the record is whole").push(package.to_owned());
            tokio::task::yield_now().await;
            let case = package.strip_prefix("fault:").and_then(|rest| rest.strip_suffix("@1.0.0"));
            let detail = case.unwrap_or_default().to_owned();
            match case {
                Some("not-found") => Err(Error::not_found(detail)),
                Some("denied") => Err(Error::denied(detail)),
                Some("invalid") => Err(Error::invalid(detail)),
                Some("unsupported") => Err(Error::unsupported(detail)),
                Some("unavailable") => Err(Error::unavailable(detail)),
                Some("hang") => std::future::pending().await,
                Some("panic") => panic!("the source panicked"),
                _ if package == ECHOER_PACKAGE => {
                    Ok(std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer"))
                }
                _ => panic!("unscripted package `{package}`"),
            }
        })
    }
}

// Two first uses of a declared package race while its source fails: they
// share the one acquisition, and each reports the source's error. The
// failure is not kept, so a first use after the load ends acquires afresh,
// even while an earlier one has yet to take the failure. A source that
// panics fails the same way: each racing first use is told the load
// panicked, from the one acquisition, and the next acquires afresh.
#[tokio::test]
async fn racing_failure() {
    const PACKAGE: &str = "fault:unavailable@1.0.0";
    const PANICKING: &str = "fault:panic@1.0.0";

    let source = Faulting::default();
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::package(PACKAGE).grants(Grants::all()))
        .guest(GuestEntry::package(PANICKING).grants(Grants::all()));
    let mut deployment = deployment(manifest, &[]).await.expect("building deployment");
    deployment.registry_source(source.clone());
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let load = || runtime.load(declared("fault:unavailable"), None);

    let loads: [_; 2] = tokio::join!(load(), load()).into();
    for loaded in loads {
        let error = loaded.expect_err("the source fails the load");
        assert_eq!(error.kind(), ErrorKind::Unavailable, "{error}");
    }
    assert_eq!(source.asked(), [PACKAGE], "the racing loads shared one acquisition");

    // an earlier first use still holds the ended load when the next arrives
    let mut earlier = pin!(load());
    assert!(poll!(&mut earlier).is_pending(), "the earlier first use began a load");
    load().await.expect_err("the load the two share fails");
    assert_eq!(source.asked(), [PACKAGE; 2], "the second first use joined the load");
    load().await.expect_err("a load of its own fails");
    assert_eq!(source.asked(), [PACKAGE; 3], "the ended load was not joined");
    earlier.await.expect_err("the earlier first use takes the failure it shared");
    assert_eq!(recorded(&runtime, "fault:unavailable"), Registered::Absent);

    // a source that panics
    let before = source.asked().len();
    let panics = || runtime.load(declared("fault:panic"), None);
    let loads: [_; 2] = tokio::join!(panics(), panics()).into();
    for loaded in loads {
        let error = loaded.expect_err("the source panics");
        assert_eq!(error.kind(), ErrorKind::Other, "{error}");
        assert!(error.to_string().contains("panicked"), "{error}");
    }
    assert_eq!(source.asked().split_off(before), [PANICKING], "the racing loads shared one call");

    panics().await.expect_err("the source panics again");
    assert_eq!(source.asked().split_off(before), [PANICKING; 2], "the next first use was afresh");
    assert_eq!(recorded(&runtime, "fault:panic"), Registered::Absent);
    runtime.shutdown();
}
