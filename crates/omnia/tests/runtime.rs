//! `omnia::runtime!` wiring and manifest lowering.

#![cfg(not(target_arch = "wasm32"))]

use std::future::{Future, ready};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use omnia::wasmtime::component::Linker;
use omnia::{
    DeploymentBuilder, ExitStatus, Grants, Host, HostCtx, Manifest, ManifestSource, Mount,
    PluginsConfig, Provides, Runtime, SourceSpec, StoreCtx,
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

mod shared_backend {
    use std::future::{Future, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{TagClient, WasiAlpha, WasiBeta, WasiGamma};

    pub static SHARED_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static PLAIN_CONNECTS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone)]
    struct SharedPlain(usize);

    impl TagClient for SharedPlain {
        fn id(&self) -> usize {
            self.0
        }
    }

    impl omnia::Connect for SharedPlain {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _options: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            let id = SHARED_CONNECTS.fetch_add(1, Ordering::SeqCst) + 1;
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
            WasiAlpha: SharedPlain,
            WasiBeta: PlainBackend,
            WasiGamma: SharedPlain,
        },
    });
}

// A `hosts:` row and `package_store:` naming one type connect it once.
mod shared_store {
    use std::future::{Future, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use omnia::futures::FutureExt as _;
    use omnia::futures::future::BoxFuture;
    use omnia::{PackageStore, Reference};

    use super::{TagClient, WasiAlpha};

    pub static CONNECTS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone)]
    struct SharedStore(usize);

    impl TagClient for SharedStore {
        fn id(&self) -> usize {
            self.0
        }
    }

    impl omnia::Connect for SharedStore {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            let id = CONNECTS.fetch_add(1, Ordering::SeqCst) + 1;
            ready(Ok(Self(id)))
        }
    }

    impl PackageStore for SharedStore {
        fn get<'a>(
            &'a self, _reference: &'a Reference,
        ) -> BoxFuture<'a, omnia::anyhow::Result<Option<Vec<u8>>>> {
            async { Ok(None) }.boxed()
        }

        fn put<'a>(
            &'a self, _reference: &'a Reference, _bytes: &'a [u8],
        ) -> BoxFuture<'a, omnia::anyhow::Result<()>> {
            async { Ok(()) }.boxed()
        }

        fn describe(&self, reference: &Reference) -> String {
            format!("the test store holds no `{}`", reference.file_name())
        }
    }

    omnia::runtime!({
        hosts: {
            WasiAlpha: SharedStore,
        },
        package_store: SharedStore,
    });
}

// `package_store:` takes a row's right-hand side, so a `match` connects the
// arm it takes and the other arm's backend is not connected.
mod store_match {
    use std::future::{Future, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use omnia::futures::FutureExt as _;
    use omnia::futures::future::BoxFuture;
    use omnia::{PackageStore, Reference};

    pub static LEFT_CONNECTS: AtomicUsize = AtomicUsize::new(0);
    pub static RIGHT_CONNECTS: AtomicUsize = AtomicUsize::new(0);

    const fn pick() -> u8 {
        0
    }

    #[derive(Clone)]
    struct Left;

    #[derive(Clone)]
    struct Right;

    impl omnia::Connect for Left {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            LEFT_CONNECTS.fetch_add(1, Ordering::SeqCst);
            ready(Ok(Self))
        }
    }

    impl omnia::Connect for Right {
        type ConnectOptions = omnia::NoOptions;

        fn connect_with(
            _: Self::ConnectOptions,
        ) -> impl Future<Output = omnia::anyhow::Result<Self>> {
            RIGHT_CONNECTS.fetch_add(1, Ordering::SeqCst);
            ready(Ok(Self))
        }
    }

    impl PackageStore for Left {
        fn get<'a>(
            &'a self, _reference: &'a Reference,
        ) -> BoxFuture<'a, omnia::anyhow::Result<Option<Vec<u8>>>> {
            async { Ok(None) }.boxed()
        }

        fn put<'a>(
            &'a self, _reference: &'a Reference, _bytes: &'a [u8],
        ) -> BoxFuture<'a, omnia::anyhow::Result<()>> {
            async { Ok(()) }.boxed()
        }

        fn describe(&self, reference: &Reference) -> String {
            format!("the test store holds no `{}`", reference.file_name())
        }
    }

    impl PackageStore for Right {
        fn get<'a>(
            &'a self, _reference: &'a Reference,
        ) -> BoxFuture<'a, omnia::anyhow::Result<Option<Vec<u8>>>> {
            async { Ok(None) }.boxed()
        }

        fn put<'a>(
            &'a self, _reference: &'a Reference, _bytes: &'a [u8],
        ) -> BoxFuture<'a, omnia::anyhow::Result<()>> {
            async { Ok(()) }.boxed()
        }

        fn describe(&self, reference: &Reference) -> String {
            format!("the test store holds no `{}`", reference.file_name())
        }
    }

    omnia::runtime!({
        package_store: match pick() {
            0 => Left,
            _ => Right,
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
                Choice(_) => Fallback,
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
            { path: "../Cargo.toml", command: true },
            { path: concat!(env!("CARGO_MANIFEST_DIR"), "/README.md") },
        ],
    });
}

mod deployment_keys {
    use std::path::PathBuf;

    fn project_root() -> PathBuf {
        PathBuf::from("/workspace/project")
    }

    fn store_root() -> PathBuf {
        PathBuf::from("/workspace/store")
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
                    mounts: ["project"],
                    hosts: ["api.example.com", "*.cdn.example.com"],
                    guests: ["target:*"],
                    interfaces: ["wasi:*", "omnia:otel"],
                },
            },
            { name: "target:mock", path: "runtime.rs", grants: {} },
        ],
        mounts: [
            { name: "project", path: project_root(), writable: true },
            { name: "store", path: store_root() },
        ],
        env: {
            inherit: ["SPECIFY_*", "HOME"],
        },
        plugins: {
            store: "store",
            grants: { mounts: ["store"], interfaces: [] },
        },
    });
}

// Non-adjacent rows sharing `Backend(options)` share one `connect_with` call.
#[test]
fn connect_options() {
    let _ = (connect_options::main, connect_options::run_with::<StubBundle>);

    let empty = connect_options::manifest().into_manifest().expect("default inline manifest");
    assert!(empty.guests.is_empty());

    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let status =
        connect_options::run(DeploymentBuilder::new().manifest(guest)).expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(connect_options::OPT_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(*connect_options::OPT_ARG.lock().expect("mutex"), Some("custom"));
    assert_eq!(connect_options::PLAIN_CONNECTS.load(Ordering::SeqCst), 1);
}

// Interleaved rows sharing a bare backend connect once; `run_with` connects nothing.
#[test]
fn shared_backend() {
    let _ = (shared_backend::main, shared_backend::manifest);

    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let status =
        shared_backend::run(DeploymentBuilder::new().manifest(guest)).expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(shared_backend::SHARED_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(shared_backend::PLAIN_CONNECTS.load(Ordering::SeqCst), 1);

    // `run_with` drives the same host wiring over a caller-supplied bundle
    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio");
    let status = rt
        .block_on(shared_backend::run_with(
            DeploymentBuilder::new().manifest(guest),
            StubBundle(StubClient),
        ))
        .expect("run_with succeeds");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(shared_backend::SHARED_CONNECTS.load(Ordering::SeqCst), 1);
}

// A row and `package_store:` naming one backend connect it once.
#[test]
fn shared_store() {
    let _ = shared_store::main;

    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let status =
        shared_store::run(DeploymentBuilder::new().manifest(guest)).expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(shared_store::CONNECTS.load(Ordering::SeqCst), 1);
}

// A `match` store connects the arm its scrutinee selects.
#[test]
fn store_match() {
    let _ = store_match::main;

    let guest = Manifest::from_wasm(test_programs::LINK_ECHOER).expect("reading echoer");
    let status =
        store_match::run(DeploymentBuilder::new().manifest(guest)).expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(store_match::LEFT_CONNECTS.load(Ordering::SeqCst), 1);
    assert_eq!(store_match::RIGHT_CONNECTS.load(Ordering::SeqCst), 0);
}

// Each arm, then a value neither arm accepts. The guard decides the arm, the
// two identical matches connect once, and the failing value connects nothing.
#[test]
fn match_row() {
    let _ = (match_row::main, match_row::run_with::<match_row::MatchedBundle>);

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
fn manifest_file() {
    let _ = (manifest_file::main, manifest_file::run, manifest_file::run_with::<()>);
    assert!(
        matches!(manifest_file::manifest(), ManifestSource::Path(path) if path.ends_with("Cargo.toml"))
    );
}

#[test]
fn inline_deployment() {
    let _ = (embedded_guests::main, embedded_guests::run, embedded_guests::run_with::<()>);
    let _ = (deployment_keys::main, deployment_keys::run, deployment_keys::run_with::<()>);

    // stem-derived names, `command: true` vs default `false`, and macro-valued `path:`
    let embedded = embedded_guests::manifest().into_manifest().expect("inline manifest");
    let [cargo, readme] = embedded.guests.as_slice() else {
        panic!("two embedded guests: {:?}", embedded.guests);
    };
    assert_eq!(cargo.name, "Cargo");
    assert!(cargo.command);
    assert_eq!(cargo.source, SourceSpec::from(include_bytes!("../Cargo.toml").as_slice()));
    assert_eq!(cargo.grants, Grants::all());

    assert_eq!(readme.name, "README");
    assert!(!readme.command);
    assert_eq!(
        readme.source,
        SourceSpec::from(
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).as_slice()
        )
    );
    assert_eq!(readme.grants, Grants::all());

    // explicit guest names and grants, expression-valued mounts, the
    // inherited environment, and `plugins` with a store and grants
    let keyed = deployment_keys::manifest().into_manifest().expect("inline manifest");
    let [specify, mock] = keyed.guests.as_slice() else {
        panic!("two named guests: {:?}", keyed.guests);
    };
    assert_eq!(specify.name, "specify");
    assert!(specify.command);
    assert_eq!(specify.source, SourceSpec::from(include_bytes!("../Cargo.toml").as_slice()));
    assert_eq!(
        specify.grants,
        Grants::none()
            .env(["SPECIFY_*"])
            .mounts(["project"])
            .hosts(["api.example.com", "*.cdn.example.com"])
            .guests(["target:*"])
            .interfaces(["wasi:*", "omnia:otel"])
    );

    assert_eq!(mock.name, "target:mock");
    assert!(!mock.command);
    assert_eq!(mock.source, SourceSpec::from(include_bytes!("runtime.rs").as_slice()));
    assert_eq!(mock.grants, Grants::none());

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
            store: Some(PathBuf::from("store")),
            registries: None,
            grants: Grants::none().mounts(["store"]),
        })
    );
}
