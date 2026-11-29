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
//! reach (deregistration, embedder re-registration) and racing loads, whose
//! interleaving a host caller controls, drive [`PluginLoader`] host-side over
//! the same runtime.

#![cfg(not(target_arch = "wasm32"))]

mod support;

use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use omnia::futures::future::BoxFuture;
use omnia::futures::poll;
use omnia::wasmtime::Engine;
use omnia::wasmtime::component::Val;
use omnia::{
    AcquireError, ChainCtx, CompileOptions, DeploymentBuilder, Digest, ExitStatus, Grants,
    GuestEntry, GuestId, LoadConflict, LoadError, Location, Manifest, Mode, Mount, NoStore, Plugin,
    PluginLoader as _, Plugins, PluginsConfig, RegistryClient, RegistryConfig, RegistrySource,
    Runtime, RuntimeOptions, SourceSpec,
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

// embedded pre-compiled bytes, so the requester loads at boot and the suite
// compiles each requester once
fn requester(wasm: &str) -> Manifest {
    let source = precompiled(wasm).expect("the requester precompiles");
    Manifest::new().guest(GuestEntry::new("requester", source).command())
}

// a path, so the requester loads only when the command drive first names it
fn path_requester(wasm: &str) -> Manifest {
    Manifest::new().guest(GuestEntry::new("requester", wasm).command())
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
    let results = runtime
        .dispatcher()
        .invoke(
            ChainCtx::server(),
            GuestId::from(target),
            Some("omnia-test:link/ops".to_owned()),
            "ping".to_owned(),
            vec![Val::String(target.to_owned()), Val::String(message.to_owned())],
        )
        .await
        .with_context(|| format!("dispatching ping to `{target}`"))?;
    match results.into_iter().next() {
        Some(Val::String(answer)) => Ok(answer),
        other => bail!("ping on `{target}` returned a non-string result: {other:?}"),
    }
}

// instantiates `guest` fresh and drives a world-level string export
async fn call_export(
    runtime: &Runtime<Backends>, guest: &str, func: &str, message: &str,
) -> Result<String> {
    let entry = runtime
        .registry()
        .get(&GuestId::from(guest))
        .with_context(|| format!("guest `{guest}` is not registered"))?;
    let results = runtime
        .lease(entry)
        .await
        .invoke(async |mut entered, instance, _bound| {
            let export = instance
                .get_func(&mut entered, func)
                .with_context(|| format!("guest `{guest}` exports `{func}`"))?;
            let mut results = vec![Val::Bool(false)];
            export
                .call_async(&mut entered, &[Val::String(message.to_owned())], &mut results)
                .await
                .map_err(anyhow::Error::from)
                .with_context(|| format!("calling `{guest}`'s `{func}`"))?;
            anyhow::Ok(results)
        })
        .await
        .with_context(|| format!("instantiating `{guest}`"))??;
    match results.into_iter().next() {
        Some(Val::String(answer)) => Ok(answer),
        other => bail!("`{guest}`'s `{func}` returned a non-string result: {other:?}"),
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

fn stage(scratch: &Scratch, name: &str, wasm: &str) -> PathBuf {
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

// a wasm-pkg `local` backend, served by the registry `registry.test`
fn stage_package(root: &Path, package: &str, wasm: &str) {
    let (name, version) = package.split_once('@').expect("test packages pin versions");
    let (namespace, name) = name.split_once(':').expect("test packages are namespaced");
    let dir = root.join(namespace).join(name);
    std::fs::create_dir_all(&dir).expect("creating package directory");
    std::fs::copy(wasm, dir.join(format!("{version}.wasm"))).expect("staging package");
}

// serves `registry.test` from the `local` backend at `root`, routing nothing to it
fn local_backend_toml(root: &Path) -> String {
    format!(
        "[registry.\"registry.test\"]\ndefault = \"local\"\n\n[registry.\"registry.test\".local]\nroot \
         = {:?}\n",
        root.display().to_string()
    )
}

// routes every package to the `local` backend at `root`
fn local_registry_toml(root: &Path) -> String {
    format!("default_registry = \"registry.test\"\n\n{}", local_backend_toml(root))
}

fn echoer_package() -> GuestEntry {
    GuestEntry::package(ECHOER_PACKAGE)
}

// The declared path source: a path guest is absent until its first use —
// here the requester naming `plugin` — when the deployment admits the file
// it declared for that name and the registry records the bytes' digest. The
// requester is a path guest too, loaded when the command drive names it.
#[tokio::test]
async fn plugins_load() {
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER));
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
        .guest(GuestEntry::new("requester", requester_bin).digest(requester_digest).command())
        .guest(GuestEntry::new("plugin", plugin_bin).digest(digest));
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

// A declared digest binds the name to exactly those bytes; the handle
// reports it back.
#[tokio::test]
async fn pinned() {
    let digest = digest_of(test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER).digest(digest));
    let status =
        run(manifest, &["declared", "plugin", &digest.to_string()]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

#[tokio::test]
async fn pin_mismatch() {
    let manifest = requester(test_programs::PLUGINS_REFUSED).guest(
        GuestEntry::new("plugin", test_programs::LINK_ECHOER).digest(Digest::of(b"other bytes")),
    );
    let runtime = boot(manifest, &["declared", "plugin", "invalid", "not its declared digest"])
        .await
        .expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent, "nothing was admitted");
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
    stage_package(scratch.path(), ECHOER_PACKAGE, plugin_bin.to_str().expect("a utf-8 path"));

    let manifest = requester(test_programs::PLUGINS_LOAD).guest(GuestEntry::new("plugin", bytes));
    let runtime = boot(manifest, &["declared", "plugin"]).await.expect("assembling runtime");
    assert_eq!(
        recorded(&runtime, "plugin"),
        Registered::Active(pinned),
        "embedded pre-compiled bytes loaded at boot"
    );
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the declared load attested the boot guest");
    runtime.shutdown();

    let rows = [
        ("unpinned path", GuestEntry::new("plugin", plugin_bin), "plugin", "unpinned", None),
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
    stage(&scratch, "payload.wasm", test_programs::LINK_ECHOER);
    let planted = scratch.path().join("plugin.bin");

    let manifest = requester(test_programs::PLUGINS_PLANT)
        .guest(GuestEntry::new("plugin", planted.clone()))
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
        .guest(GuestEntry::new("plugin", scratch.path().join("plugin.wasm")))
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
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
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

// An embedder's registry source replaces the declared routing wholesale: the
// manifest declares no `registries`, and the selected client serves the
// package.
#[tokio::test]
async fn custom_registry_source() {
    let scratch = scratch();
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
    let client = RegistryClient::from_toml(Some(&local_registry_toml(scratch.path())), NoStore)
        .expect("the local registry configuration parses");

    let manifest = requester(test_programs::PLUGINS_LOAD).guest(echoer_package());
    let mut deployment =
        deployment(manifest, &["declared", ECHOER_NAME]).await.expect("building deployment");
    deployment.registry_source(client);
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    runtime.shutdown();
}

// A package the registry has no release of is not found: retrying the same
// reference cannot succeed.
#[tokio::test]
async fn package_not_found() {
    let scratch = scratch();
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .guest(echoer_package())
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    let status =
        run(manifest, &["declared", ECHOER_NAME, "not-found", "resolving `test:echoer@1.0.0`"])
            .await
            .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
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
        .guest(GuestEntry::new("junk", junk))
        .guest(GuestEntry::new("absent", absent))
        // no `plugins` at all: nothing routes any package, and no store holds one
        .guest(echoer_package())
        // a guest declared under another name is still just a name
        .guest(GuestEntry::new("other", test_programs::LINK_ECHOER));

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

// A `registries` configuration that routes nothing for a package's namespace
// finds no release, naming the namespace, rather than reaching a fallback.
#[tokio::test]
async fn unrouted_namespace() {
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .guest(echoer_package())
        .registries(RegistryConfig::contents("[namespace_registries]\nwasi = \"wasi.dev\"\n"));
    let status = run(manifest, &["declared", ECHOER_NAME, "not-found", "`test` namespace"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

// A path the requester names loads through the read-only mount it lies
// beneath — `.` for a bare relative path, a mount's name as its prefix
// otherwise — registers as its file stem, and records the bytes' digest.
#[tokio::test]
async fn mounted_path() {
    let scratch = scratch();
    stage(&scratch, "adapters/plugin.wasm", test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_LOAD).mounts([scratch.mount(false)]);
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

    let manifest = requester(test_programs::PLUGINS_LOAD).mounts([scratch.mount_as("code", false)]);
    let status =
        run(manifest, &["path", "code/adapters/plugin.wasm"]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a named mount is addressed by its name");
}

// A path whose stem is an active guest attests it when the bytes are the
// same: the deployment booted the echoer from embedded bytes, and the
// requester names its file.
#[tokio::test]
async fn active_stem() {
    let scratch = scratch();
    stage(&scratch, "echoer.wasm", test_programs::LINK_ECHOER);
    let echoer = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("echoer", echoer))
        .mounts([scratch.mount(false)]);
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
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);

    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER))
        .guest(GuestEntry::new(ECHOER_NAME, test_programs::LINK_ECHOER))
        .mounts([scratch.mount(false)])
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
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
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
// artifact, a malformed or missed pin, and a stem the deployment declares
// (the requester itself, declared as a path, loaded and running). Nothing a
// row names is ever admitted — the requester stays the registry's one guest.
#[tokio::test]
async fn named_locations() {
    let scratch = scratch();
    stage(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    scratch.write("junk.wasm", b"not a component");
    scratch.write("requester.wasm", changed_echoer(b"impostor"));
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

    let rows: [&[&str]; 16] = [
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
        &["path", "requester.wasm", "denied", "declares"],
    ];
    let manifest = path_requester(test_programs::PLUGINS_REFUSED).mounts([scratch.mount(false)]);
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
        .guest(GuestEntry::new("echoer", echoer))
        .mounts([scratch.mount(false)]);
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
    stage(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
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
}

// A link beneath a read-only mount that leads outside it is denied by the
// directory the mount opened, so nothing outside the grant is read.
#[cfg(unix)]
#[tokio::test]
async fn escaping_link() {
    let scratch = scratch();
    let outside = omnia_test::host::scratch();
    let target = stage(&outside, "plugin.wasm", test_programs::LINK_ECHOER);
    std::os::unix::fs::symlink(&target, scratch.path().join("plugin.wasm"))
        .expect("linking outside the mount");

    let manifest = requester(test_programs::PLUGINS_REFUSED).mounts([scratch.mount(false)]);
    let runtime = boot(manifest, &["path", "plugin.wasm", "denied", "led outside"])
        .await
        .expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent, "nothing was admitted");
    runtime.shutdown();
}

// A writable mount that shares or nests a read-only mount's directory
// refuses at assembly, naming both: written through one view, a component
// would load through the other. Read-only mounts nest freely.
#[tokio::test]
async fn overlapping_mounts() {
    let scratch = scratch();
    std::fs::create_dir(scratch.path().join("out")).expect("creating out");
    let out = |writable| omnia::Mount {
        name: "out".to_owned(),
        path: scratch.path().join("out"),
        writable,
    };

    for mounts in [
        vec![scratch.mount(false), out(true)],
        vec![scratch.mount(true), out(false)],
        vec![scratch.mount(false), scratch.mount_as("shared", true)],
    ] {
        let manifest = path_requester(test_programs::PLUGINS_LOAD).mounts(mounts);
        let Err(error) = boot(manifest, &[]).await else {
            panic!("the overlap is refused");
        };
        let detail = format!("{error:#}");
        assert!(detail.contains("writable mount"), "{detail}");
        assert!(detail.contains("read-only mount"), "{detail}");
    }

    let manifest =
        path_requester(test_programs::PLUGINS_LOAD).mounts([scratch.mount(false), out(false)]);
    boot(manifest, &[]).await.expect("read-only mounts may nest").shutdown();
}

// macOS firmlinks the data volume at `/System/Volumes/Data`, the one second
// path with its own canonical form a test reaches unprivileged: mounting the
// scratch directory through both is still one directory, told apart by
// identity rather than path.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn overlap_across_firmlink() {
    let scratch = scratch();
    let root = scratch.path().canonicalize().expect("canonical scratch dir");
    let relative = root.strip_prefix("/").expect("a canonical path is absolute");
    let alias = Path::new("/System/Volumes/Data").join(relative);
    assert_ne!(
        alias.canonicalize().expect("the firmlinked path resolves"),
        root,
        "the firmlink keeps a canonical path of its own"
    );

    let manifest = path_requester(test_programs::PLUGINS_LOAD).mounts([
        Mount {
            name: ".".to_owned(),
            path: root,
            writable: false,
        },
        Mount {
            name: "out".to_owned(),
            path: alias,
            writable: true,
        },
    ]);
    let Err(error) = boot(manifest, &[]).await else {
        panic!("one directory through two paths is refused");
    };
    let detail = format!("{error:#}");
    assert!(detail.contains("writable mount"), "{detail}");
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

// The deployment's `registries` outranks the registry a load names: a
// package whose namespace it routes — here through the default — is denied
// rather than fetched elsewhere, and the denial names both registries.
#[tokio::test]
async fn endpoint_routed() {
    let scratch = scratch();
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    let status = run(
        manifest,
        &["release@other.test", ECHOER_PACKAGE, "denied", "routed to `registry.test`"],
    )
    .await
    .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

// A namespace the deployment routes nowhere is fetched from the registry the
// load names — one the deployment's `registries` configures but routes
// nothing to.
#[tokio::test]
async fn endpoint_unrouted() {
    let scratch = scratch();
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .registries(RegistryConfig::contents(local_backend_toml(scratch.path())));
    let status =
        run(manifest, &["release@registry.test", ECHOER_PACKAGE]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

// The registry a load names is held to the loading guest's `hosts` before
// anything is fetched, and so is every hop its fetch makes. A malformed one
// is invalid whether or not the grants list hosts, and `*` reaches no
// address however it is spelled.
#[tokio::test]
async fn endpoint_hosts() {
    let scratch = scratch();
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
    let loopback = Loopback::serve().await;
    let registries =
        RegistryConfig::contents(local_backend_toml(scratch.path()) + &loopback.toml());
    let requester = |wasm: &str, grants: Grants| {
        let source = precompiled(wasm).expect("the requester precompiles");
        let entry = GuestEntry::new("requester", source).command().grants(grants);
        Manifest::new().guest(entry).registries(registries.clone())
    };

    let manifest = requester(test_programs::PLUGINS_LOAD, Grants::all().hosts(["registry.test"]));
    let status =
        run(manifest, &["release@registry.test", ECHOER_PACKAGE]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");

    let outside: &[&str] =
        &["release@other.test", ECHOER_PACKAGE, "denied", "registry `other.test` is a host"];
    let malformed: &[&str] =
        &["release@bad name", ECHOER_PACKAGE, "invalid", "registry `bad name` is not a valid name"];
    let address: &[&str] =
        &["release@127.0.0.1.", ECHOER_PACKAGE, "denied", "registry `127.0.0.1.` is a host"];
    for (grants, rows) in [
        (Grants::all().hosts(["registry.test"]), vec![outside, malformed]),
        (Grants::all(), vec![malformed]),
        (Grants::all().hosts(["*"]), vec![address]),
    ] {
        let manifest = requester(test_programs::PLUGINS_REFUSED, grants);
        let status = run(manifest, &rows.join(&"--")).await.expect("deployment runs");
        assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    }

    // the loopback redirects the layer to its address, a hop the grants refuse
    let echoer = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let layer = format!("/v2/test/echoer/blobs/{}", Digest::of(&echoer));
    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, "/v2/test/echoer/manifests/1.0.0", support::manifest(&echoer)),
        Exchange::new(NAME, layer, redirect(&loopback.url(ADDRESS, "/layer"))),
    ]);
    let release = format!("release@{}", loopback.name());
    let manifest = requester(test_programs::PLUGINS_REFUSED, Grants::all().hosts([NAME]));
    let row = [release.as_str(), ECHOER_PACKAGE, "denied", "leads to `127.0.0.1`"];
    let status = run(manifest, &row).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    loopback.finish();
}

// Loading a name that is already active attests it — a boot guest from
// embedded bytes, the requester the command drive loaded — with the digest
// its registration recorded for its bytes.
#[tokio::test]
async fn plugins_attest() {
    let bytes = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let manifest =
        path_requester(test_programs::PLUGINS_ATTEST).guest(GuestEntry::new("echoer", bytes));
    let echoer = digest_of(test_programs::LINK_ECHOER).to_string();
    let runtime = boot(manifest.clone(), &["echoer", &echoer]).await.expect("assembling runtime");
    assert_eq!(recorded(&runtime, "echoer"), Registered::Active(echoer.parse().expect("digest")));
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a boot guest attests with its digest");
    runtime.shutdown();
    let requester = digest_of(test_programs::PLUGINS_ATTEST).to_string();
    let status = run(manifest, &["requester", &requester]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester attests itself");
}

// Admission does not require a linked export: a component exporting no
// `omnia-test:link/ops` loads (it stays reachable through the host
// `Dispatcher`), and a link call to it fails at the call site — the polyfill
// traps the requester, so the failure is observed here, after the load.
#[tokio::test]
async fn plugins_unlinked() {
    let manifest = requester(test_programs::PLUGINS_UNLINKED)
        .guest(GuestEntry::new("noseam", test_programs::LINK_FULL));
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");

    let error = runtime.run_command().await.expect_err("the link call traps the requester");
    assert!(
        recorded(&runtime, "noseam") != Registered::Absent,
        "the load succeeded before the call failed: {error:#}"
    );
    let detail = format!("{error:#}");
    assert!(
        detail.contains("guest `noseam` exports no interface `omnia-test:link/ops`"),
        "the trap diagnoses the unlinked target: {detail}"
    );
    runtime.shutdown();
}

// Plugin without link: the requester imports no `ops`, loads a host-only
// handler and exits, then the host drives it through the Dispatcher. The
// requester is the CLI's `run <component>` shape: the file is read at
// startup, so it loads at boot under its stem and is the sole exporter. The
// assembled runtime already carries the loader, so a second install refuses.
// Invalid grants are refused before that check.
#[tokio::test]
async fn plugins_host_only() {
    let manifest = Manifest::from_wasm(test_programs::PLUGINS_HOST_ONLY)
        .expect("the component is read")
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER));
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");
    assert_eq!(
        recorded(&runtime, "plugins_host_only"),
        Registered::Active(digest_of(test_programs::PLUGINS_HOST_ONLY)),
        "the requester loaded at boot under its file stem"
    );
    let error = Plugins::install(&runtime, Grants::none().mounts(["dta"]))
        .expect_err("the grants name a mount the deployment lacks");
    assert!(format!("{error:#}").contains("`mounts` entry `dta`"), "{error:#}");
    let error =
        Plugins::install(&runtime, Grants::all()).expect_err("the loader is installed once");
    assert!(format!("{error:#}").contains("installs exactly once"), "{error:#}");

    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's load held");
    assert_ne!(
        recorded(&runtime, "plugin"),
        Registered::Absent,
        "the host-only handler is registered"
    );

    let answer = invoke_ping(&runtime, "plugin", "hi").await.expect("host dispatch");
    assert_eq!(answer, "plugin pong: hi");
    runtime.shutdown();
}

// Link + plugin, mixed: one loaded plugin exports the linked interface and
// answers a guest call; another exports nothing linked, loads fine, and is
// driven host-side. Both loads succeed — no admission check.
#[tokio::test]
async fn plugins_mixed() {
    let manifest = requester(test_programs::PLUGINS_MIXED)
        .guest(GuestEntry::new("echoer", test_programs::LINK_ECHOER))
        .guest(GuestEntry::new("handler", test_programs::LINK_FULL));
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");

    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_ne!(recorded(&runtime, "echoer"), Registered::Absent, "the link target is registered");
    assert_ne!(
        recorded(&runtime, "handler"),
        Registered::Absent,
        "the host-only handler is registered"
    );

    let answer =
        call_export(&runtime, "handler", "poke", "hi").await.expect("host dispatch of the handler");
    assert_eq!(answer, "echoer pong: hi");
    runtime.shutdown();
}

// The command guest loads the guest its arguments name and calls it over the
// link. The loaded guest answers with the argv it sees, and the requester
// asserts that argv is empty.
#[tokio::test]
async fn plugins_arguments() {
    let scratch = scratch();
    stage(&scratch, "adapter.wasm", test_programs::LINK_ARGUMENTS);
    let manifest = requester(test_programs::PLUGINS_ARGUMENTS).mounts([scratch.mount(false)]);
    let status = run(manifest, &["adapter.wasm"]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
}

// The requester's grants reach one of the deployment's two read-only mounts,
// and every guest it loads but the declared `secret`. `[plugins.grants]`
// reaches both mounts and the `omnia-test:` packages, so only the requester's
// grants refuse the linked `full`.
#[tokio::test]
async fn plugins_grants() {
    let (store, vault) = (scratch(), scratch());
    stage(&store, "tool.wasm", test_programs::LINK_ECHOER);
    stage(&store, "full.wasm", test_programs::LINK_FULL);
    stage(&vault, "tool.wasm", test_programs::LINK_ECHOER);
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
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER))
        .guest(GuestEntry::new("secret", test_programs::LINK_ECHOER))
        .mounts([store.mount_as("store", false), vault.mount_as("vault", false)])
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
// staged bytes and records their digest.
#[tokio::test]
async fn reload_after_deregister() {
    let scratch = scratch();
    let staged = stage(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    // The requester guest is manifest ballast: these loads are host-driven.
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", staged.clone()));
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
    runtime.shutdown();
}

// The declared digest outlives any one registration: once the staged file
// changes, a re-load fails rather than binding the name to new bytes.
#[tokio::test]
async fn pinned_reload() {
    let scratch = scratch();
    let staged = stage(&scratch, "plugin.wasm", test_programs::LINK_ECHOER);
    let manifest = path_requester(test_programs::PLUGINS_LOAD).guest(
        GuestEntry::new("plugin", staged.clone()).digest(digest_of(test_programs::LINK_ECHOER)),
    );
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");

    let first = runtime
        .load(declared("plugin"), None)
        .await
        .expect("the pinned bytes load")
        .expect("no conflict");
    runtime.deregister(first.id()).expect("deregistering the loaded plugin");
    std::fs::write(&staged, changed_echoer(b"pinned")).expect("re-staging");

    let stale =
        runtime.load(declared("plugin"), None).await.expect_err("the staged bytes miss the pin");
    assert!(
        matches!(&stale, LoadError::Invalid(detail) if detail.contains("not its declared digest")),
        "{stale:?}"
    );
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent, "nothing was admitted");
    runtime.shutdown();
}

// A declared name is bound by its entry alone on every admission path, the
// embedder's `Runtime::register` included: other bytes cannot seat under a
// deregistered declared name for the next declared load to attest, so that
// load reaches the entry's own source again.
#[tokio::test]
async fn reregister() {
    let manifest = path_requester(test_programs::PLUGINS_LOAD)
        .guest(GuestEntry::new("plugin", test_programs::LINK_ECHOER));
    let runtime = boot(manifest, &[]).await.expect("assembling runtime");

    let first =
        runtime.load(declared("plugin"), None).await.expect("first load").expect("no conflict");
    runtime.deregister(first.id()).expect("deregistering the loaded plugin");
    let refused = runtime
        .register("plugin", changed_echoer(b"reregister"), Grants::all())
        .await
        .expect_err("a declared name is its entry's alone");
    assert!(format!("{refused:#}").contains("declares"), "{refused:#}");
    assert_eq!(recorded(&runtime, "plugin"), Registered::Absent, "nothing seated under the name");

    let reloaded = runtime
        .load(declared("plugin"), None)
        .await
        .expect("the entry loads again")
        .expect("no conflict");
    assert_eq!(reloaded.id(), first.id());
    assert_eq!(reloaded.digest(), first.digest(), "the declared source was re-admitted");
    runtime.shutdown();
}

// Two callers load one path at once, then two paths of one stem: the same
// bytes attest the registration the first seat made, and other bytes answer
// a conflict naming it, whichever load seats first.
#[tokio::test(flavor = "multi_thread")]
async fn racing_paths() {
    let scratch = scratch();
    stage(&scratch, "a/plugin.wasm", test_programs::LINK_ECHOER);
    scratch.write("b/plugin.wasm", changed_echoer(b"racing"));
    let manifest = path_requester(test_programs::PLUGINS_LOAD).mounts([scratch.mount(false)]);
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
) -> [Result<Result<Plugin, LoadConflict>, LoadError>; 2] {
    let [first, second] = paths.map(|path| {
        let runtime = runtime.clone();
        let from = Location::Path(path.to_owned());
        tokio::spawn(async move { runtime.load(from, None).await })
    });
    [first.await.expect("the first completes"), second.await.expect("the second completes")]
}

// Compile-time proof that the macro's inline keys lower into the manifest
// data this crate consumes: a `package` guest with a `digest` and a route
// list per trigger, named by its reference; a named package pinned in
// uppercase hex; and the `plugins` block with the store that keeps them and
// the `registries` contents that route them.
mod loader_grammar {
    omnia::runtime!({
        guests: [
            {
                package: "acme:tool@1.2.3",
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
                digest: "sha256:E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
            },
        ],
        plugins: {
            store: "~/.app/store",
            registries: "default_registry = \"ghcr.io\"\n",
        },
    });
}

#[test]
fn loader_grammar() {
    // Touch the generated entry points so the compile-only module above is
    // reachable for dead-code analysis.
    let _ = (loader_grammar::main, loader_grammar::run, loader_grammar::run_with::<()>);
    let manifest = loader_grammar::manifest().into_manifest().expect("inline source resolves");
    assert_eq!(
        manifest.plugins,
        Some(PluginsConfig {
            store: Some(PathBuf::from("~/.app/store")),
            registries: Some(RegistryConfig::contents("default_registry = \"ghcr.io\"\n")),
            grants: Grants::all(),
        }),
        "the store is carried as written; `~/` expands when the deployment builds"
    );
    let [tool, pinned] = manifest.guests.as_slice() else {
        panic!("two guests: {:?}", manifest.guests);
    };
    assert_eq!(tool.name, "acme:tool", "the reference without its version");
    assert_eq!(tool.digest, Some(Digest::of(b"")), "the empty input's digest, as written");
    assert!(matches!(&tool.source, SourceSpec::Package(package) if package == "acme:tool@1.2.3"));
    assert_eq!(tool.routes.http, ["/", "/api"], "a macro-valued pattern lands as its value");
    assert_eq!(tool.routes.messaging, ["orders.>"]);
    assert_eq!(tool.routes.websocket, ["chat.*"]);

    assert_eq!(pinned.name, "pinned", "a `name:` overrides the reference");
    assert_eq!(pinned.digest, Some(Digest::of(b"")), "uppercase hex decodes to the same digest");
    assert!(matches!(&pinned.source, SourceSpec::Package(package) if package == "acme:tool@2.0.0"));
}

// the file the deployment's store keeps the echoer package under
const ECHOER_STORED: &str = "test_echoer@1.0.0.wasm";

fn store_root(scratch: &Scratch) -> PathBuf {
    scratch.path().join("store")
}

// A package a guest names is fetched once: the first start writes the
// release to the store after hashing it, and the second start serves it from
// there with no registry routed at all — the store is the one place a
// package's bytes come from once it holds them.
#[tokio::test]
async fn second_start() {
    let scratch = scratch();
    let store = store_root(&scratch);
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);

    let manifest = requester(test_programs::PLUGINS_LOAD)
        .store(&store)
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    assert!(!store.exists(), "the store is created on first use");
    let status = run(manifest, &["release", ECHOER_PACKAGE]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(
        Digest::of(&std::fs::read(store.join(ECHOER_STORED)).expect("the release was written")),
        digest_of(test_programs::LINK_ECHOER),
        "the fetched release is stored under its reference"
    );

    // nothing routes the package now; the store alone answers
    let manifest = requester(test_programs::PLUGINS_LOAD).store(&store);
    let status = run(manifest, &["release", ECHOER_PACKAGE]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the stored release loaded");
}

// A release copied into the store under its reference loads with no registry
// configured, held to the pin the load carries.
#[tokio::test]
async fn stored_release() {
    let scratch = scratch();
    let store = store_root(&scratch);
    std::fs::create_dir_all(&store).expect("creating the store");
    std::fs::copy(test_programs::LINK_ECHOER, store.join(ECHOER_STORED))
        .expect("copying the release into the store");
    let digest = digest_of(test_programs::LINK_ECHOER).to_string();

    let manifest = requester(test_programs::PLUGINS_LOAD).store(&store);
    let status =
        run(manifest, &["release", ECHOER_PACKAGE, &digest]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the copied release loaded, pinned");

    let other = Digest::of(b"other bytes").to_string();
    let missed = format!("found={digest} current=none");
    let manifest = requester(test_programs::PLUGINS_REFUSED).store(&store);
    let status = run(manifest, &["release", ECHOER_PACKAGE, "conflict", &missed, &other])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "a mismatched pin conflicts against the store");
}

// A backend named as `package_store:`, over no store directory. The releases
// and the calls live in statics, reset between the two runs.
mod backend_store {
    use std::future::{Future, ready};
    use std::sync::Mutex;

    use omnia::futures::FutureExt as _;
    use omnia::futures::future::BoxFuture;
    use omnia::{PackageStore, Reference};
    use omnia_wasi_otel::{OtelDefault, WasiOtel};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Call {
        Get(bool),
        Put,
    }

    static CALLS: Mutex<Vec<Call>> = Mutex::new(Vec::new());
    static RELEASE: Mutex<Option<(String, Vec<u8>)>> = Mutex::new(None);

    pub fn calls() -> Vec<Call> {
        CALLS.lock().expect("calls").clone()
    }

    pub fn reset() {
        CALLS.lock().expect("calls").clear();
        *RELEASE.lock().expect("release") = None;
    }

    pub fn hold(package: &str, bytes: Vec<u8>) {
        *RELEASE.lock().expect("release") = Some((package.to_owned(), bytes));
    }

    fn release(package: &str) -> Option<Vec<u8>> {
        RELEASE
            .lock()
            .expect("release")
            .as_ref()
            .filter(|(name, _)| name == package)
            .map(|(_, bytes)| bytes.clone())
    }

    pub fn stored(package: &str) -> Option<Vec<u8>> {
        release(package)
    }

    #[derive(Clone)]
    struct Store;

    impl omnia::Connect for Store {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            ready(Ok(Self))
        }
    }

    impl PackageStore for Store {
        fn get<'a>(
            &'a self, reference: &'a Reference,
        ) -> BoxFuture<'a, omnia::anyhow::Result<Option<Vec<u8>>>> {
            let package = reference.to_string();
            async move {
                let found = release(&package);
                CALLS.lock().expect("calls").push(Call::Get(found.is_some()));
                Ok(found)
            }
            .boxed()
        }

        fn put<'a>(
            &'a self, reference: &'a Reference, bytes: &'a [u8],
        ) -> BoxFuture<'a, omnia::anyhow::Result<()>> {
            let package = reference.to_string();
            let bytes = bytes.to_vec();
            async move {
                *RELEASE.lock().expect("release") = Some((package, bytes));
                CALLS.lock().expect("calls").push(Call::Put);
                Ok(())
            }
            .boxed()
        }

        fn describe(&self, reference: &Reference) -> String {
            format!("the test store holds no `{}`", reference.file_name())
        }
    }

    omnia::runtime!({
        mode: command,
        hosts: {
            WasiOtel: OtelDefault,
        },
        package_store: Store,
    });
}

// The store already holds the release, and no registry is routed: the load
// reads it and writes nothing. Then the store starts empty and the deployment
// routes the package: the read misses and the fetched release is written.
#[test]
fn backend_store() {
    let echoer = std::fs::read(test_programs::LINK_ECHOER).expect("reading the echoer");
    let run = |manifest: Manifest| {
        backend_store::run(
            DeploymentBuilder::new()
                .manifest(manifest)
                .args(["release".to_owned(), ECHOER_PACKAGE.to_owned()]),
        )
        .expect("deployment runs")
    };

    backend_store::reset();
    backend_store::hold(ECHOER_PACKAGE, echoer.clone());
    let manifest = requester(test_programs::PLUGINS_LOAD);
    assert_eq!(run(manifest), ExitStatus::SUCCESS, "the stored release loaded");
    let seen = backend_store::calls();
    assert_eq!(
        seen.iter().filter(|call| matches!(call, backend_store::Call::Put)).count(),
        0,
        "{seen:?}"
    );
    assert!(seen.iter().all(|call| matches!(call, backend_store::Call::Get(true))), "{seen:?}");
    assert_eq!(seen.len(), 3, "the requester reads the release once per load: {seen:?}");

    let scratch = scratch();
    stage_package(scratch.path(), ECHOER_PACKAGE, test_programs::LINK_ECHOER);
    backend_store::reset();
    let manifest = requester(test_programs::PLUGINS_LOAD)
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    assert_eq!(run(manifest), ExitStatus::SUCCESS, "the fetched release loaded");
    let seen = backend_store::calls();
    let misses = seen.iter().filter(|call| matches!(call, backend_store::Call::Get(false))).count();
    let hits = seen.iter().filter(|call| matches!(call, backend_store::Call::Get(true))).count();
    let writes = seen.iter().filter(|call| matches!(call, backend_store::Call::Put)).count();
    assert_eq!((misses, hits, writes), (2, 1, 2), "{seen:?}");
    assert_eq!(backend_store::stored(ECHOER_PACKAGE).as_deref(), Some(echoer.as_slice()));
}

// A manifest that also names a store directory is refused before a guest runs.
#[test]
fn two_stores() {
    let scratch = scratch();
    let store = scratch.path().join("store");
    let manifest = requester(test_programs::PLUGINS_LOAD).store(&store);
    let error = backend_store::run(
        DeploymentBuilder::new()
            .manifest(manifest)
            .args(["release".to_owned(), ECHOER_PACKAGE.to_owned()]),
    )
    .expect_err("a store directory beside a store backend is refused");
    let message = format!("{error:#}");
    assert!(
        message.contains(&store.display().to_string()),
        "the refusal names the directory: {message}"
    );
    assert!(message.contains("store directory"), "the refusal names the directory: {message}");
}

// A pre-compiled release a registry serves is refused before it is written,
// so the store holds nothing a later start would load.
#[tokio::test]
async fn precompiled_with_store() {
    let scratch = scratch();
    let store = store_root(&scratch);
    let plugin_bin = precompile(&scratch, "plugin.bin", test_programs::LINK_ECHOER);
    stage_package(scratch.path(), ECHOER_PACKAGE, plugin_bin.to_str().expect("a utf-8 path"));

    let manifest = requester(test_programs::PLUGINS_REFUSED)
        .store(&store)
        .registries(RegistryConfig::contents(local_registry_toml(scratch.path())));
    let status = run(manifest, &["release", ECHOER_PACKAGE, "invalid", "pre-compiled"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert!(!store.join(ECHOER_STORED).exists(), "nothing was written to the store");
}

// A release fetched from the registry a load names, for a namespace the
// deployment routes nowhere, is served to that load and kept nowhere: the
// store holds the deployment's word alone. Otherwise a loading guest could
// plant bytes of its choosing under a reference the deployment later
// acquires on its own, where the store answers before the routing refusal.
#[tokio::test]
async fn endpoint_with_store() {
    let scratch = scratch();
    let store = store_root(&scratch);
    let planted = scratch.path().join("planted.wasm");
    std::fs::write(&planted, changed_echoer(b"planted")).expect("staging the planted release");
    stage_package(scratch.path(), ECHOER_PACKAGE, planted.to_str().expect("a utf-8 path"));

    let manifest = requester(test_programs::PLUGINS_LOAD)
        .store(&store)
        .registries(RegistryConfig::contents(local_backend_toml(scratch.path())));
    let status =
        run(manifest, &["release@registry.test", ECHOER_PACKAGE]).await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the load was served from the registry it named");
    assert!(!store.join(ECHOER_STORED).exists(), "the named registry's release was not stored");

    // with nothing routed and nothing named, the release is still not found:
    // the store did not learn the reference
    let manifest = requester(test_programs::PLUGINS_REFUSED).store(&store);
    let status = run(manifest, &["release", ECHOER_PACKAGE, "not-found", "`test` namespace"])
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the routing refusal was not bypassed");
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
    stage(&scratch, "requester.wasm", test_programs::PLUGINS_LOAD);
    let registry = scratch.path().join("registry");
    stage_package(&registry, ECHOER_PACKAGE, test_programs::LINK_ECHOER);
    scratch.write("wasm-pkg.toml", local_registry_toml(&registry));
    std::fs::create_dir(scratch.path().join("code")).expect("creating the mount");
    scratch.write(
        "omnia.toml",
        format!(
            "[[guest]]\nsource.path = \"requester.wasm\"\ncommand = true\n\n\
             [[guest]]\nsource.package = \"{ECHOER_PACKAGE}\"\n\n\
             [[mount]]\nname = \"code\"\npath = \"code\"\n\n\
             [plugins]\nstore = \"store\"\nregistries.path = \"wasm-pkg.toml\"\n"
        ),
    );

    let manifest = Manifest::load(scratch.path().join("omnia.toml")).expect("the manifest loads");
    let names: Vec<_> = manifest.guests.iter().map(|guest| guest.name.as_str()).collect();
    assert_eq!(names, ["requester", ECHOER_NAME]);
    assert_eq!(manifest.mounts[0].path, scratch.path().join("code"));
    assert!(!manifest.mounts[0].writable, "a mount is read-only unless it says otherwise");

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
            "[[guest]]\nname = \"requester\"\nsource.path = {:?}\ncommand = true\n\n\
             [[mount]]\nname = \"work\"\npath = \"~/work\"\n\n\
             [plugins]\nstore = \"~/store\"\n",
            test_programs::PLUGINS_LOAD
        ),
    );
    let manifest =
        Manifest::load(scratch.path().join("deploy/omnia.toml")).expect("the manifest loads");
    assert_eq!(manifest.mounts[0].path, PathBuf::from("~/work"), "left for the home to expand");
    assert_eq!(manifest.store_root(), Some(Path::new("~/store")), "left for the home to expand");
    let deployment =
        deployment(manifest, &["release", ECHOER_PACKAGE]).await.expect("building deployment");
    let mounts = deployment.mounts();
    let work = mounts.entries().iter().find(|mount| mount.name == "work").expect("the mount");
    assert_eq!(
        work.host_path.canonicalize().expect("the mount exists"),
        scratch.path().join("work").canonicalize().expect("the directory exists"),
        "the mount expanded against the overlaid home"
    );
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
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

// runs `wasm` as the requester over a `Faulting` registry source, and
// answers the packages the source was asked for
async fn faulted(wasm: &str, args: &[&str]) -> Vec<String> {
    let source = Faulting::default();
    let mut deployment = deployment(requester(wasm), args).await.expect("building deployment");
    deployment.registry_source(source.clone());
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let status = runtime.run_command().await.expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the requester's assertions all held");
    assert_eq!(runtime.registry().len(), 1, "only the requester loaded");
    runtime.shutdown();
    source.asked()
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
    ) -> BoxFuture<'a, Result<Vec<u8>, AcquireError>> {
        Box::pin(async move {
            assert_eq!(endpoint, None, "the loads name no registry");
            self.asked.lock().expect("the record is whole").push(package.to_owned());
            tokio::task::yield_now().await;
            let case = package.strip_prefix("fault:").and_then(|rest| rest.strip_suffix("@1.0.0"));
            let detail = case.unwrap_or_default().to_owned();
            match case {
                Some("not-found") => Err(AcquireError::NotFound(detail)),
                Some("denied") => Err(AcquireError::Denied(detail)),
                Some("invalid") => Err(AcquireError::Invalid(detail)),
                Some("unsupported") => Err(AcquireError::Unsupported(detail)),
                Some("unavailable") => Err(AcquireError::Unavailable(detail)),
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

// The one case only a registry source reports for a release reaches the
// wire as the source sent it.
#[tokio::test]
async fn unsupported_release() {
    let reference = "fault:unsupported@1.0.0";
    let args = ["release", reference, "unsupported", "unsupported"];
    let asked = faulted(test_programs::PLUGINS_REFUSED, &args).await;
    assert_eq!(asked, [reference]);
}

// Two first uses of a declared package race while its source fails: they
// share the one acquisition, and each reports the source's error. The
// failure is not kept, so a first use after the load ends acquires afresh,
// even while an earlier one has yet to take the failure.
#[tokio::test]
async fn racing_failure() {
    const PACKAGE: &str = "fault:unavailable@1.0.0";

    let source = Faulting::default();
    let manifest = path_requester(test_programs::PLUGINS_LOAD).guest(GuestEntry::package(PACKAGE));
    let mut deployment = deployment(manifest, &[]).await.expect("building deployment");
    deployment.registry_source(source.clone());
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let load = || runtime.load(declared("fault:unavailable"), None);

    let loads: [_; 2] = tokio::join!(load(), load()).into();
    for loaded in loads {
        assert!(matches!(&loaded, Err(LoadError::Unavailable(_))), "{loaded:?}");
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
    runtime.shutdown();
}

// Two first uses of a declared package race while its source panics: each is
// told the load panicked, from the one acquisition, and the next first use
// acquires afresh.
#[tokio::test]
async fn racing_panic() {
    const PACKAGE: &str = "fault:panic@1.0.0";

    let source = Faulting::default();
    let manifest = path_requester(test_programs::PLUGINS_LOAD).guest(GuestEntry::package(PACKAGE));
    let mut deployment = deployment(manifest, &[]).await.expect("building deployment");
    deployment.registry_source(source.clone());
    let runtime =
        deployment.assemble(Backends::defaults().await).await.expect("assembling runtime");
    let load = || runtime.load(declared("fault:panic"), None);

    let loads: [_; 2] = tokio::join!(load(), load()).into();
    for loaded in loads {
        assert!(
            matches!(&loaded, Err(LoadError::Other(detail)) if detail.contains("panicked")),
            "{loaded:?}"
        );
    }
    assert_eq!(source.asked(), [PACKAGE], "the racing loads shared one acquisition");

    load().await.expect_err("the source panics again");
    assert_eq!(source.asked(), [PACKAGE; 2], "the next first use acquired afresh");
    assert_eq!(recorded(&runtime, "fault:panic"), Registered::Absent);
    runtime.shutdown();
}
