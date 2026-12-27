//! Acquisition, store first, over wasm-pkg-client's `local` backend and a
//! loopback registry: a stored release served with no registry, a fetched
//! one verified and written once, what the store never reads, configuration
//! routing, the registry a load names and every hop its fetch makes, and
//! unrouted packages — all offline.

mod support;

use std::path::Path;
use std::time::Duration;

use hyper::{Response, StatusCode};
use omnia::wasmtime::Engine;
use omnia::{CompileOptions, Digest, Error, ErrorKind, Grants, RegistrySource as _};
use omnia_plugin::{FsStore, NoStore, PackageStore, Reference, RegistryClient};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::JoinSet;
use wasm_pkg_client::Config;

use self::support::{
    ADDRESS, Exchange, Loopback, METADATA, NAME, Reply, framed, local, manifest, not_found,
    redirect, reply, stage,
};

const PACKAGE: &str = "test:adapter@1.0.0";
// the file the store keeps `PACKAGE` under
const STORED: &str = "test_adapter@1.0.0.wasm";
const DEFAULT_REGISTRY: &str = "registry.test";
// A closed local port: connection refused immediately, no network reached.
const UNROUTABLE_REGISTRY: &str = "127.0.0.1:1";

fn defaulting_to(name: &str) -> Config {
    let mut config = Config::empty();
    config.set_default_registry(Some(name.parse().expect("test registry name parses")));
    config
}

fn configured(settings: &str) -> Config {
    Config::from_toml(settings).expect("test registry settings parse")
}

// routes every package to a local backend at `root`
fn routed_to(root: &Path) -> Config {
    configured(&format!(
        "default_registry = \"{DEFAULT_REGISTRY}\"\n\n{}",
        local(DEFAULT_REGISTRY, root)
    ))
}

// storeless, defaulting to a local backend at `root`
fn registry_acquirer(root: &Path) -> RegistryClient {
    RegistryClient::new(routed_to(root), NoStore)
}

fn reference(package: &str) -> Reference {
    package.parse().expect("test references are exact")
}

// what `omnia compile` writes
fn precompiled(scratch: &Path) -> Vec<u8> {
    let target = scratch.join("echoer.bin");
    omnia::compile::compile(
        Path::new(test_programs::LINK_ECHOER),
        Some(target.clone()),
        None,
        &CompileOptions::default(),
    )
    .expect("compiling the echoer");
    let bytes = std::fs::read(target).expect("reading the compiled echoer");
    assert!(Engine::detect_precompiled(&bytes).is_some(), "what it wrote is pre-compiled");
    bytes
}

// A fetched release is written to the store once it has hashed, so the next
// acquisition is served from the store with no registry reached — the
// registry republishing the version changes nothing until the file goes.
#[tokio::test]
async fn fetch_through_store() {
    let registry = TempDir::new().expect("registry dir");
    let store = TempDir::new().expect("store dir");
    stage(registry.path(), PACKAGE, b"first bytes");
    let acquirer = RegistryClient::new(routed_to(registry.path()), FsStore::open(store.path()));

    assert!(!store.path().join(STORED).exists(), "the store starts empty");
    let bytes = acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect("fetches");
    assert_eq!(bytes, b"first bytes");
    let stored = std::fs::read(store.path().join(STORED)).expect("the release was written");
    assert_eq!(stored, b"first bytes", "under the reference's `_` spelling");

    stage(registry.path(), PACKAGE, b"second bytes");
    let bytes = acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect("serves the store");
    assert_eq!(bytes, b"first bytes", "the stored release is final");

    std::fs::remove_file(store.path().join(STORED)).expect("removing the stored release");
    let bytes = acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect("fetches again");
    assert_eq!(bytes, b"second bytes", "removing the file is the refresh");
}

// A file copied under a reference is served with no registry reached at
// all: nothing routes the package, and the registry would not answer.
#[tokio::test]
async fn stored_without_registry() {
    let store = TempDir::new().expect("store dir");
    std::fs::write(store.path().join(STORED), b"copied bytes").expect("copying into the store");
    let acquirer = RegistryClient::new(Config::empty(), FsStore::open(store.path()));

    let bytes = acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect("the store answers");
    assert_eq!(bytes, b"copied bytes");
    let bytes = acquirer
        .acquire(PACKAGE, Some(UNROUTABLE_REGISTRY), &Grants::all())
        .await
        .expect("still answers");
    assert_eq!(bytes, b"copied bytes", "a stored release is served whatever registry is named");
}

// Only the `namespace_name@version.wasm` spelling is a stored release: the
// `:` spelling, the bare name, and wkg's temporary files are never read.
#[tokio::test]
async fn off_reference_names() {
    let store = TempDir::new().expect("store dir");
    for name in ["test:adapter@1.0.0.wasm", "adapter.wasm", ".wkg-get-test_adapter@1.0.0.wasm"] {
        std::fs::write(store.path().join(name), b"off-reference bytes").expect("writing a file");
    }
    let acquirer = RegistryClient::new(Config::empty(), FsStore::open(store.path()));

    let error =
        acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect_err("nothing stored answers");
    assert!(
        matches!(failed_as(&error, ErrorKind::NotFound), Some(detail) if detail.contains("no registry routes") && detail.contains(STORED)),
        "the refusal names the file the store would read: {error:?}"
    );
}

// A configuration that routes the package nowhere — no default, no mapping
// for its namespace — refuses before any registry is dialled, naming the
// namespace and the store that holds no file for it.
#[tokio::test]
async fn unrouted_package() {
    let registry = TempDir::new().expect("registry dir");
    let store = TempDir::new().expect("store dir");
    stage(registry.path(), PACKAGE, b"component bytes");
    let config = configured(&local(DEFAULT_REGISTRY, registry.path()));
    let acquirer = RegistryClient::new(config, FsStore::open(store.path()));

    let error = acquirer
        .acquire(PACKAGE, None, &Grants::all())
        .await
        .expect_err("nothing routes the package");
    let root = store.path().display().to_string();
    assert!(
        matches!(failed_as(&error, ErrorKind::NotFound), Some(detail) if detail.contains("no registry routes") && detail.contains("`test` namespace") && detail.contains(&root) && detail.contains(STORED)),
        "refusal names the namespace, the store, and the file: {error:?}"
    );
    assert!(!store.path().join(STORED).exists(), "nothing was written");

    let storeless = RegistryClient::new(Config::empty(), NoStore);
    let error = storeless
        .acquire(PACKAGE, None, &Grants::all())
        .await
        .expect_err("nothing routes the package");
    assert!(
        matches!(failed_as(&error, ErrorKind::NotFound), Some(detail) if detail.contains("no store is attached")),
        "refusal says no store could hold it: {error:?}"
    );
}

// The registry's digest is checked before anything is written, and a
// pre-compiled release is refused the same way — nothing of either lands in
// the store, so a later acquisition reaches the registry again.
#[tokio::test]
async fn precompiled_release() {
    let registry = TempDir::new().expect("registry dir");
    let store = TempDir::new().expect("store dir");
    stage(registry.path(), PACKAGE, precompiled(registry.path()));
    let acquirer = RegistryClient::new(routed_to(registry.path()), FsStore::open(store.path()));

    let error =
        acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect_err("pre-compiled is refused");
    assert!(
        matches!(failed_as(&error, ErrorKind::Invalid), Some(detail) if detail.contains("pre-compiled")),
        "refusal: {error:?}"
    );
    assert!(!store.path().join(STORED).exists(), "nothing was written");

    stage(registry.path(), PACKAGE, b"raw bytes");
    let bytes =
        acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect("the raw release fetches");
    assert_eq!(bytes, b"raw bytes");
}

// A store that cannot be read is a source that may recover, not a refusal.
#[tokio::test]
async fn unreadable_store() {
    let scratch = TempDir::new().expect("scratch dir");
    let root = scratch.path().join("not-a-directory");
    std::fs::write(&root, b"a file where the store root should be").expect("writing the file");
    let acquirer = RegistryClient::new(Config::empty(), FsStore::open(&root));

    let error = acquirer
        .acquire(PACKAGE, None, &Grants::all())
        .await
        .expect_err("the store cannot be read");
    assert_eq!(error.kind(), ErrorKind::Unavailable, "unavailable: {error:?}");
}

// `put` never replaces: a release already stored stays as it is, and a
// missing root is created on the first write.
#[tokio::test]
async fn put_twice() {
    let scratch = TempDir::new().expect("scratch dir");
    let root = scratch.path().join("store");
    let store = FsStore::open(&root);
    let reference = reference(PACKAGE);

    assert!(store.get(&reference).await.expect("a missing root reads empty").is_none());
    store.put(&reference, b"first").await.expect("the first write creates the root");
    store.put(&reference, b"second").await.expect("a second write is a no-op");
    let held = store.get(&reference).await.expect("the store reads").expect("the release");
    assert_eq!(held, b"first");
    assert_eq!(std::fs::read(root.join(STORED)).expect("the file"), b"first");
    let entries = std::fs::read_dir(&root).expect("listing the store").count();
    assert_eq!(entries, 1, "no temporary file is left behind");
}

// Racing puts of one release each file their own temp, so the one that
// lands is whole and the rest are the no-replace rule holding. A put blocks
// its worker, so a worker per put keeps all sixteen in flight at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn concurrent_puts() {
    let scratch = TempDir::new().expect("scratch dir");
    let store = FsStore::open(scratch.path());
    let payloads: Vec<Vec<u8>> = (0..16u8).map(|byte| vec![byte; 1 << 16]).collect();

    let mut puts = JoinSet::new();
    for payload in payloads.clone() {
        let store = store.clone();
        puts.spawn(async move {
            let reference = reference(PACKAGE);
            store.put(&reference, &payload).await
        });
    }
    while let Some(put) = puts.join_next().await {
        put.expect("the put task completes").expect("every put lands");
    }

    let held = store.get(&reference(PACKAGE)).await.expect("the store reads").expect("the release");
    assert!(payloads.contains(&held), "the release is one put's whole bytes");
    let entries = std::fs::read_dir(scratch.path()).expect("listing the store").count();
    assert_eq!(entries, 1, "no temporary file is left behind");
}

#[tokio::test]
async fn network_failure() {
    let acquirer = RegistryClient::new(defaulting_to(UNROUTABLE_REGISTRY), NoStore);

    let error = acquirer
        .acquire(PACKAGE, None, &Grants::all())
        .await
        .expect_err("the registry is unreachable");
    assert!(
        matches!(failed_as(&error, ErrorKind::Unavailable), Some(detail) if detail.contains("resolving")),
        "resolution failure: {error:?}"
    );
}

// The configuration alone decides a package's registry: a package override
// first, then its namespace, then the default.
#[tokio::test]
async fn config_routing() {
    let default_root = TempDir::new().expect("default registry dir");
    stage(default_root.path(), PACKAGE, b"default registry bytes");
    stage(default_root.path(), "acme:ledger@2.1.0", b"default ledger bytes");
    let acme_root = TempDir::new().expect("acme registry dir");
    stage(acme_root.path(), "acme:ledger@2.1.0", b"acme registry bytes");
    stage(acme_root.path(), "acme:pinned@1.0.0", b"acme pinned bytes");
    let pinned_root = TempDir::new().expect("pinned registry dir");
    stage(pinned_root.path(), "acme:pinned@1.0.0", b"pinned registry bytes");

    let config = configured(&format!(
        "default_registry = \"{DEFAULT_REGISTRY}\"\n\n\
         [namespace_registries]\nacme = \"acme.test\"\n\n\
         [package_registry_overrides]\n\"acme:pinned\" = \"pinned.test\"\n\n{}{}{}",
        local(DEFAULT_REGISTRY, default_root.path()),
        local("acme.test", acme_root.path()),
        local("pinned.test", pinned_root.path()),
    ));
    let acquirer = RegistryClient::new(config, NoStore);

    let unmapped = acquirer.acquire(PACKAGE, None, &Grants::all()).await.expect("default acquires");
    assert_eq!(unmapped, b"default registry bytes", "an unmapped namespace falls to the default");
    let namespaced =
        acquirer.acquire("acme:ledger@2.1.0", None, &Grants::all()).await.expect("acme acquires");
    assert_eq!(namespaced, b"acme registry bytes", "a mapped namespace routes past the default");
    let pinned =
        acquirer.acquire("acme:pinned@1.0.0", None, &Grants::all()).await.expect("pinned acquires");
    assert_eq!(pinned, b"pinned registry bytes", "a package override beats its namespace");
}

// The registry a load names serves a namespace the configuration routes
// nowhere, for that load alone, and gives way to the configuration's
// routing — namespace or default — everywhere else: a load cannot re-route a
// package the deployment has placed. Naming the routed registry itself
// changes nothing, so that release is the deployment's word and is stored.
#[tokio::test]
async fn named_endpoint() {
    let default_root = TempDir::new().expect("default registry dir");
    stage(default_root.path(), PACKAGE, b"default registry bytes");
    let acme_root = TempDir::new().expect("acme registry dir");
    stage(acme_root.path(), "acme:ledger@2.1.0", b"acme registry bytes");
    let named_root = TempDir::new().expect("named registry dir");
    stage(named_root.path(), PACKAGE, b"named registry bytes");
    stage(named_root.path(), "acme:ledger@2.1.0", b"named ledger bytes");
    stage(named_root.path(), "other:tool@1.0.0", b"named tool bytes");
    let store = TempDir::new().expect("store dir");

    let unrouted = configured(&format!(
        "[namespace_registries]\nacme = \"acme.test\"\n\n{}{}",
        local("acme.test", acme_root.path()),
        local("named.test", named_root.path()),
    ));
    let acquirer = RegistryClient::new(unrouted, FsStore::open(store.path()));
    let bytes = acquirer
        .acquire(PACKAGE, Some("named.test"), &Grants::all())
        .await
        .expect("named acquires");
    assert_eq!(bytes, b"named registry bytes", "an unrouted namespace takes the named registry");
    assert!(
        !store.path().join(STORED).exists(),
        "a release from the registry a load names is not stored"
    );
    let unnamed = acquirer
        .acquire(PACKAGE, None, &Grants::all())
        .await
        .expect_err("the named registry routed nothing beyond its load");
    assert!(
        matches!(failed_as(&unnamed, ErrorKind::NotFound), Some(detail) if detail.contains("no registry routes")),
        "refusal: {unnamed:?}"
    );
    let routed = acquirer
        .acquire("acme:ledger@2.1.0", Some("named.test"), &Grants::all())
        .await
        .expect_err("a routed namespace is not re-routed");
    assert!(
        matches!(failed_as(&routed, ErrorKind::Denied), Some(detail) if detail.contains("routed to `acme.test`") && detail.contains("`named.test`")),
        "refusal names both registries: {routed:?}"
    );
    let same = acquirer
        .acquire("acme:ledger@2.1.0", Some("acme.test"), &Grants::all())
        .await
        .expect("naming the routed registry agrees with it");
    assert_eq!(same, b"acme registry bytes");
    let stored = std::fs::read(store.path().join("acme_ledger@2.1.0.wasm"))
        .expect("the routed release was written");
    assert_eq!(stored, b"acme registry bytes");
    let malformed = acquirer
        .acquire("other:tool@1.0.0", Some("not a registry"), &Grants::all())
        .await
        .expect_err("a malformed registry name is refused");
    assert!(
        matches!(failed_as(&malformed, ErrorKind::Invalid), Some(detail) if detail.contains("not a valid name")),
        "refusal: {malformed:?}"
    );

    let defaulted = configured(&format!(
        "default_registry = \"{DEFAULT_REGISTRY}\"\n\n{}{}",
        local(DEFAULT_REGISTRY, default_root.path()),
        local("named.test", named_root.path()),
    ));
    let acquirer = RegistryClient::new(defaulted, NoStore);
    let error = acquirer
        .acquire(PACKAGE, Some("named.test"), &Grants::all())
        .await
        .expect_err("a default registry routes every namespace");
    assert!(
        matches!(failed_as(&error, ErrorKind::Denied), Some(detail) if detail.contains("routed to `registry.test`")),
        "refusal: {error:?}"
    );
}

// the release the loopback serves, under `PACKAGE`
const CONTENT: &[u8] = b"loopback component bytes";
const MANIFEST: &str = "/v2/test/adapter/manifests/1.0.0";

#[tokio::test]
async fn named_registry_protocols() {
    let loopback = Loopback::serve().await;
    let named = loopback.name();
    let grants = Grants::all().hosts([NAME]);
    let config = configured(&format!("[registry.\"{named}\"]\ndefault = \"unsupported\"\n"));
    let acquirer = RegistryClient::new(config, NoStore);
    loopback.script([]);
    let backend = acquirer
        .acquire(PACKAGE, Some(&named), &grants)
        .await
        .expect_err("the named fetch cannot use this backend");
    assert!(backend.to_string().contains("configured with the `unsupported` backend"));
    loopback.finish();

    // An OCI config would select OCI implicitly and override the metadata.
    let acquirer = RegistryClient::new(Config::empty(), NoStore);
    let preferred = json!({ "preferredProtocol": "unsupported" });
    loopback.script([Exchange::new(NAME, METADATA, metadata(&preferred))]);
    let protocol = acquirer
        .acquire(PACKAGE, Some(&named), &grants)
        .await
        .expect_err("the named fetch cannot use the preferred protocol");
    assert!(protocol.to_string().contains("prefers the `unsupported` protocol"));
    loopback.finish();
    assert_eq!(
        [backend.kind(), protocol.kind()],
        [ErrorKind::Unsupported; 2],
        "neither capability refusal is retryable"
    );

    let acquirer = RegistryClient::new(configured(&loopback.toml()), NoStore);
    loopback.script([
        Exchange::new(NAME, METADATA, metadata(&preferred)),
        Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
        Exchange::new(NAME, layer(""), content()),
    ]);
    let fetched = acquirer
        .acquire(PACKAGE, Some(&named), &grants)
        .await
        .expect("configured OCI overrides the metadata's preference");
    assert_eq!(fetched, CONTENT);
    loopback.finish();

    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
        Exchange::new(NAME, layer(""), reply(StatusCode::SERVICE_UNAVAILABLE, &[], "")),
    ]);
    let error = acquirer
        .acquire(PACKAGE, Some(&named), &grants)
        .await
        .expect_err("the OCI layer is unavailable");
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    loopback.finish();

    let acquirer = RegistryClient::new(Config::empty(), NoStore);
    let error = acquirer
        .acquire(PACKAGE, Some(UNROUTABLE_REGISTRY), &Grants::all())
        .await
        .expect_err("the OCI registry is unreachable");
    assert_eq!(error.kind(), ErrorKind::Unavailable);

    let config =
        configured(&format!("[registry.\"{named}\".oci]\nprotocol = \"not-a-transport\"\n"));
    let acquirer = RegistryClient::new(config, NoStore);
    loopback.script([]);
    let error = acquirer
        .acquire(PACKAGE, Some(&named), &grants)
        .await
        .expect_err("the OCI settings are malformed");
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    loopback.finish();
}

// Every way the loopback serves the release, fetched first under a grant of
// its host name alone, then of that name on the registry's port, and then
// under every host. A fetch with a hop to the address is refused at that hop,
// before it connects, and succeeds once every host is granted. The rest
// succeed under all three. A hop to another port of the granted name is
// refused under a grant of the registry's port. A realm is sent the
// deployment's credentials for the registry and no others.
#[tokio::test]
async fn registry_hops() {
    let loopback = Loopback::serve().await;
    let config = Config::from_toml(&loopback.toml()).expect("the loopback's settings parse");
    let acquirer = RegistryClient::new(config, NoStore);
    let named = loopback.name();
    let held = Grants::all().hosts([NAME]);
    let ported = Grants::all().hosts([named.as_str()]);
    let denied = |fetched: &Result<Vec<u8>, Error>, destination: &str| {
        let needle = format!("registry `{named}` leads to `{destination}`");
        matches!(fetched.as_ref().err().and_then(|error| failed_as(error, ErrorKind::Denied)), Some(detail) if detail.contains(&needle))
    };

    for fetch in Fetch::ALL {
        for grants in [&held, &ported] {
            let mut exchanges = fetch.exchanges(&loopback);
            let refused = exchanges.iter().position(|exchange| exchange.host == ADDRESS);
            exchanges.truncate(refused.unwrap_or(exchanges.len()));
            loopback.script(exchanges);
            let fetched = acquirer.acquire(PACKAGE, Some(&named), grants).await;
            if refused.is_some() {
                assert!(
                    denied(&fetched, &loopback.authority(ADDRESS)),
                    "{fetch:?} is refused at the hop to the address: {fetched:?}"
                );
            } else {
                assert_eq!(fetched.expect("fetches"), CONTENT, "{fetch:?}");
            }
            loopback.finish();
        }

        loopback.script(fetch.exchanges(&loopback));
        let fetched = acquirer.acquire(PACKAGE, Some(&named), &Grants::all()).await;
        assert_eq!(fetched.expect("fetches under every host"), CONTENT, "{fetch:?}");
        loopback.finish();
    }

    // the closed port is never dialled, so nothing but the grant refuses it
    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
        Exchange::new(NAME, layer(""), redirect(&format!("http://{NAME}:1/layer"))),
    ]);
    let fetched = acquirer.acquire(PACKAGE, Some(&named), &ported).await;
    assert!(denied(&fetched, &format!("{NAME}:1")), "the hop to port 1: {fetched:?}");
    loopback.finish();

    loopback.script([]);
    let elsewhere = Grants::all().hosts([format!("{NAME}:1")]);
    let fetched = acquirer.acquire(PACKAGE, Some(&named), &elsewhere).await;
    assert!(denied(&fetched, &named), "the registry's own port: {fetched:?}");
    loopback.finish();

    let credentials = "auth = { username = \"omnia\", password = \"secret\" }\n";
    let config = Config::from_toml(&format!("{}{credentials}", loopback.toml()))
        .expect("the loopback's settings parse");
    let acquirer = RegistryClient::new(config, NoStore);
    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, MANIFEST, challenge(&loopback.url(NAME, "/token"))),
        Exchange {
            authorization: Some("Basic b21uaWE6c2VjcmV0".to_owned()),
            ..Exchange::new(NAME, "/token", token())
        },
        bearer(Exchange::new(NAME, MANIFEST, manifest(CONTENT))),
        bearer(Exchange::new(NAME, layer(""), content())),
    ]);
    let fetched = acquirer.acquire(PACKAGE, Some(&named), &held).await;
    assert_eq!(fetched.expect("fetches with the deployment's credentials"), CONTENT);
    loopback.finish();
}

// How the loopback serves `CONTENT`: what its metadata says, and where a
// realm or a redirect sends the fetch.
#[derive(Clone, Copy, Debug)]
enum Fetch {
    NoMetadata,
    PrefixedMetadata,
    MetadataRedirect,
    MetadataHost,
    TokenRealm,
    ManifestRedirect,
    LayerRedirect,
}

impl Fetch {
    const ALL: [Self; 7] = [
        Self::NoMetadata,
        Self::PrefixedMetadata,
        Self::MetadataRedirect,
        Self::MetadataHost,
        Self::TokenRealm,
        Self::ManifestRedirect,
        Self::LayerRedirect,
    ];

    // every exchange the fetch makes once every host is granted
    fn exchanges(self, loopback: &Loopback) -> Vec<Exchange> {
        let address = |path: &str| loopback.url(ADDRESS, path);
        match self {
            Self::NoMetadata => vec![
                Exchange::new(NAME, METADATA, not_found()),
                Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
                Exchange::new(NAME, layer(""), content()),
            ],
            Self::PrefixedMetadata => vec![
                Exchange::new(
                    NAME,
                    METADATA,
                    metadata(&json!({
                        "preferredProtocol": "oci",
                        "oci": { "registry": loopback.name(), "namespacePrefix": "acme/" },
                    })),
                ),
                Exchange::new(NAME, "/v2/acme/test/adapter/manifests/1.0.0", manifest(CONTENT)),
                Exchange::new(NAME, layer("acme/"), content()),
            ],
            Self::MetadataRedirect => vec![
                Exchange::new(NAME, METADATA, redirect(&address(METADATA))),
                Exchange::new(ADDRESS, METADATA, not_found()),
                Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
                Exchange::new(NAME, layer(""), content()),
            ],
            Self::MetadataHost => vec![
                Exchange::new(
                    NAME,
                    METADATA,
                    metadata(&json!({ "oci": { "registry": loopback.authority(ADDRESS) } })),
                ),
                Exchange::new(ADDRESS, MANIFEST, manifest(CONTENT)),
                Exchange::new(ADDRESS, layer(""), content()),
            ],
            Self::TokenRealm => vec![
                Exchange::new(NAME, METADATA, not_found()),
                Exchange::new(NAME, MANIFEST, challenge(&address("/token"))),
                Exchange::new(ADDRESS, "/token", token()),
                bearer(Exchange::new(NAME, MANIFEST, manifest(CONTENT))),
                bearer(Exchange::new(NAME, layer(""), content())),
            ],
            Self::ManifestRedirect => vec![
                Exchange::new(NAME, METADATA, not_found()),
                Exchange::new(NAME, MANIFEST, redirect(&address(MANIFEST))),
                Exchange::new(ADDRESS, MANIFEST, manifest(CONTENT)),
                Exchange::new(NAME, layer(""), content()),
            ],
            Self::LayerRedirect => vec![
                Exchange::new(NAME, METADATA, not_found()),
                Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
                Exchange::new(NAME, layer(""), redirect(&address("/layer"))),
                Exchange::new(ADDRESS, "/layer", content()),
            ],
        }
    }
}

// the path of `CONTENT`'s layer, under a repository `prefix`
fn layer(prefix: &str) -> String {
    format!("/v2/{prefix}test/adapter/blobs/{}", Digest::of(CONTENT))
}

fn content() -> Reply {
    reply(StatusCode::OK, &[], CONTENT)
}

fn endless() -> Reply {
    Response::builder().status(StatusCode::OK).body(framed("", true)).expect("a well-formed reply")
}

// the wasm config oci-wasm parses while resolving a routed release
fn wasm_config() -> String {
    format!(
        r#"{{"created":"2020-01-01T00:00:00Z","author":null,"architecture":"wasm","os":"wasip1","layerDigests":["{}"],"component":null}}"#,
        Digest::of(CONTENT)
    )
}

fn config_blob(config: &str) -> String {
    format!("/v2/test/adapter/blobs/{}", Digest::of(config.as_bytes()))
}

fn routed_manifest(config: &str) -> Reply {
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.wasm.config.v0+json",
            "digest": Digest::of(config.as_bytes()).to_string(),
            "size": config.len(),
        },
        "layers": [{
            "mediaType": "application/wasm",
            "digest": Digest::of(CONTENT).to_string(),
            "size": CONTENT.len(),
        }],
    });
    reply(
        StatusCode::OK,
        &[("content-type", "application/vnd.oci.image.manifest.v1+json")],
        manifest.to_string(),
    )
}

fn metadata(document: &serde_json::Value) -> Reply {
    reply(StatusCode::OK, &[("content-type", "application/json")], document.to_string())
}

fn challenge(realm: &str) -> Reply {
    let challenge = format!("Bearer realm=\"{realm}\",service=\"loopback\"");
    reply(StatusCode::UNAUTHORIZED, &[("www-authenticate", &challenge)], "")
}

fn token() -> Reply {
    reply(StatusCode::OK, &[("content-type", "application/json")], r#"{"token":"t0ken"}"#)
}

// `exchange`, carrying the token `token` issues
fn bearer(exchange: Exchange) -> Exchange {
    Exchange {
        authorization: Some("Bearer t0ken".to_owned()),
        ..exchange
    }
}

// An endless response is refused at the size limit, before anything is
// stored: the package from a routed registry, the package from a registry
// the load names, and that registry's metadata. Without the cap the body
// never ends, so the test bounds its own wait.
#[tokio::test]
async fn endless_response() {
    // above the manifest and the wasm config, so only the endless body crosses it
    const LIMIT: usize = 2048;
    const WAIT: Duration = Duration::from_secs(5);

    let store = TempDir::new().expect("store dir");
    let loopback = Loopback::serve().await;
    let named = loopback.name();

    let routed =
        Config::from_toml(&format!("default_registry = \"{named}\"\n\n{}", loopback.toml()))
            .expect("the loopback's settings parse");
    let acquirer = RegistryClient::new(routed, FsStore::open(store.path())).max_bytes(LIMIT);
    let config = wasm_config();
    // wasm-pkg-client probes `/v2/` before each request when the registry
    // sends no authentication challenge, and reads the config blob itself
    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, "/v2/", reply(StatusCode::OK, &[], "")),
        Exchange::new(NAME, "/v2/", reply(StatusCode::OK, &[], "")),
        Exchange::new(NAME, MANIFEST, routed_manifest(&config)),
        Exchange::new(NAME, "/v2/", reply(StatusCode::OK, &[], "")),
        Exchange::new(NAME, config_blob(&config), reply(StatusCode::OK, &[], config)),
        Exchange::new(NAME, "/v2/", reply(StatusCode::OK, &[], "")),
        Exchange::new(NAME, layer(""), endless()),
    ]);
    let error = tokio::time::timeout(WAIT, acquirer.acquire(PACKAGE, None, &Grants::all()))
        .await
        .expect("the routed fetch ends")
        .expect_err("an endless package is refused");
    assert!(
        matches!(failed_as(&error, ErrorKind::Invalid), Some(detail) if detail.contains("byte limit")),
        "routed package: {error:?}"
    );
    loopback.finish();

    let config = Config::from_toml(&loopback.toml()).expect("the loopback's settings parse");
    let acquirer = RegistryClient::new(config, FsStore::open(store.path())).max_bytes(LIMIT);
    loopback.script([
        Exchange::new(NAME, METADATA, not_found()),
        Exchange::new(NAME, MANIFEST, manifest(CONTENT)),
        Exchange::new(NAME, layer(""), endless()),
    ]);
    let error = tokio::time::timeout(WAIT, acquirer.acquire(PACKAGE, Some(&named), &Grants::all()))
        .await
        .expect("the named fetch ends")
        .expect_err("an endless package is refused");
    assert!(
        matches!(failed_as(&error, ErrorKind::Invalid), Some(detail) if detail.contains("byte limit")),
        "named package: {error:?}"
    );
    loopback.finish();

    loopback.script([Exchange::new(NAME, METADATA, endless())]);
    let error = tokio::time::timeout(WAIT, acquirer.acquire(PACKAGE, Some(&named), &Grants::all()))
        .await
        .expect("the metadata fetch ends")
        .expect_err("endless metadata is refused");
    assert!(
        matches!(failed_as(&error, ErrorKind::Invalid), Some(detail) if detail.contains("byte limit")),
        "named metadata: {error:?}"
    );
    loopback.finish();

    assert!(!store.path().join(STORED).exists(), "nothing was written");
}

#[tokio::test]
async fn unresolvable_packages() {
    let registry = TempDir::new().expect("registry dir");
    stage(registry.path(), PACKAGE, b"component bytes");
    let acquirer = registry_acquirer(registry.path());

    let unversioned = acquirer
        .acquire("test:adapter", None, &Grants::all())
        .await
        .expect_err("exact version is mandatory");
    assert!(
        matches!(failed_as(&unversioned, ErrorKind::Invalid), Some(detail) if detail.contains("exact version")),
        "refusal: {unversioned:?}"
    );

    let latest = acquirer
        .acquire("test:adapter@latest", None, &Grants::all())
        .await
        .expect_err("nothing resolves latest");
    assert!(
        matches!(failed_as(&latest, ErrorKind::Invalid), Some(detail) if detail.contains("exact semver version")),
        "refusal: {latest:?}"
    );

    let absent = acquirer
        .acquire("test:absent@1.0.0", None, &Grants::all())
        .await
        .expect_err("an absent package fails");
    assert_eq!(
        absent.kind(),
        ErrorKind::NotFound,
        "an authoritative miss is not found: {absent:?}"
    );
}

// the detail of an error of `kind`, `None` for any other
fn failed_as(error: &Error, kind: ErrorKind) -> Option<String> {
    (error.kind() == kind).then(|| error.to_string())
}
