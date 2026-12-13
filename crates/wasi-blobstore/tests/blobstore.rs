//! End-to-end tests for `omnia:blobstore`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime against
//! the in-memory default. The guest asserts what it observes across the
//! boundary (and traps on failure); the host side seeds a container and
//! asserts what persisted after the run.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use omnia::{ExitStatus, Provides};
use omnia_test::host::{Backends, Deployment};
use omnia_wasi_blobstore::{
    BlobStoreClient, BlobStoreDefault, Bytes, Container, ContainerMetadata, Etag, FutureResult,
    Limits, ObjectMetadata, Page, Precondition, WasiBlobStore,
};
use omnia_wasi_otel::WasiOtel;

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_blobstore!();

async fn run_guest<B: Provides<WasiBlobStore> + Provides<WasiOtel>>(wasm: &str, backends: B) {
    let status = Deployment::new()
        .guest("guest", wasm)
        .run_host::<WasiBlobStore, _>(backends)
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest `{wasm}` failed");
}

#[tokio::test]
async fn blobstore_blob_store() {
    let backends = Backends::defaults().await;
    let seeded = backends.blobstore.create_container("seeded".to_owned()).await.expect("seeded");
    let seed = seeded.write_data("from-host".to_owned(), b"hello".to_vec().into(), None);
    seed.await.expect("seed").expect("no precondition");

    run_guest(test_programs::BLOBSTORE_BLOB_STORE, backends.clone()).await;

    // the guest's bytes are stored as they are
    assert_eq!(backends.object("contract-host", "raw").await, Some(b"raw".to_vec()));
}

#[tokio::test]
async fn blobstore_container() {
    let defaults = Backends::defaults().await;
    let probe = Probe::new(defaults.blobstore.clone(), Limits::default());
    let backends = defaults.blobstore(probe);
    backends.blobstore.create_container("objects".to_owned()).await.expect("objects");

    run_guest(test_programs::BLOBSTORE_CONTAINER, backends.clone()).await;

    // a write the guest abandoned or cut short stored nothing, and a refused
    // upload stored nothing
    assert_eq!(backends.object("objects", "digits").await, Some(b"0123456789".to_vec()));
    assert_eq!(backends.object("objects", "abandoned").await, None);
    assert_eq!(backends.object("objects", "short").await, None);
    assert_eq!(backends.object("objects", "big").await, None);

    // every call whose precondition failed left its objects as they were
    assert_eq!(backends.object("objects", "guarded").await, Some(b"kept".to_vec()));
    assert_eq!(backends.object("objects", "source").await, Some(b"source".to_vec()));

    // the object written once the deleted name existed again
    assert_eq!(backends.object("deleted", "doc").await, Some(b"new".to_vec()));

    // a container that does not exist holds no object
    assert_eq!(backends.object("absent", "doc").await, None);
}

#[tokio::test]
async fn blobstore_oversized() {
    let defaults = Backends::defaults().await;
    let limits = Limits {
        max_bytes: LIMIT as u64,
    };
    let probe = Probe::new(defaults.blobstore.clone(), limits);
    let backends = defaults.blobstore(probe.clone());
    let objects = backends.blobstore.create_container("objects".to_owned()).await.expect("objects");

    // the pattern the guest's `pattern` rebuilds to check the bytes it reads
    let big: Vec<u8> = (0..251).cycle().take(MIB).collect();
    for (name, data) in [
        ("big", Bytes::from(big.clone())),
        ("grown", Bytes::from_static(b"short")),
        ("grown-over", Bytes::from_static(b"short")),
    ] {
        objects
            .write_data(name.to_owned(), data, None)
            .await
            .expect("seed object")
            .expect("no precondition");
    }
    probe.replace_after_stat("grown", vec![b'x'; 100].into());
    probe.replace_after_stat("grown-over", vec![b'y'; LIMIT + 1].into());

    run_guest(test_programs::BLOBSTORE_OVERSIZED, backends.clone()).await;

    assert_eq!(probe.max_read(), LIMIT, "a read past the limit reached the backend");
    assert_eq!(backends.object("objects", "big").await, Some(big));

    // only the write within its size and the limit stored anything
    for name in ["declared-ten", "undeclared", "declared-mib", "copied", "renamed"] {
        assert_eq!(backends.object("objects", name).await, None, "`{name}` was stored");
    }
    assert_eq!(backends.object("objects", "exact").await, Some(vec![0; LIMIT]));
}

const LIMIT: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;

// The in-memory default behind the limits a scenario states. Its containers
// record the most bytes one read returned, and yield once in `write_data` so
// every `put` is still pending after its first poll.
#[derive(Clone, Debug)]
struct Probe {
    inner: BlobStoreDefault,
    limits: Limits,
    max_read: Arc<AtomicUsize>,
    on_stat: Arc<Mutex<HashMap<String, Bytes>>>,
}

impl Probe {
    fn new(inner: BlobStoreDefault, limits: Limits) -> Self {
        Self {
            inner,
            limits,
            max_read: Arc::new(AtomicUsize::new(0)),
            on_stat: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn max_read(&self) -> usize {
        self.max_read.load(Ordering::Relaxed)
    }

    fn replace_after_stat(&self, name: &str, replacement: Bytes) {
        self.on_stat.lock().expect("on_stat lock").insert(name.to_owned(), replacement);
    }

    fn wrap(&self, opened: FutureResult<Arc<dyn Container>>) -> FutureResult<Arc<dyn Container>> {
        let max_read = Arc::clone(&self.max_read);
        let on_stat = Arc::clone(&self.on_stat);
        Box::pin(async move {
            let inner = opened.await?;
            Ok(Arc::new(ProbeContainer {
                inner,
                max_read,
                on_stat,
            }) as Arc<dyn Container>)
        })
    }
}

impl BlobStoreClient for Probe {
    fn create_container(&self, name: String) -> FutureResult<Arc<dyn Container>> {
        self.wrap(self.inner.create_container(name))
    }

    fn get_container(&self, name: String) -> FutureResult<Arc<dyn Container>> {
        self.wrap(self.inner.get_container(name))
    }

    fn delete_container(&self, name: String) -> FutureResult<()> {
        self.inner.delete_container(name)
    }

    fn container_exists(&self, name: String) -> FutureResult<bool> {
        self.inner.container_exists(name)
    }

    fn limits(&self) -> Limits {
        self.limits
    }
}

#[derive(Debug)]
struct ProbeContainer {
    inner: Arc<dyn Container>,
    max_read: Arc<AtomicUsize>,
    on_stat: Arc<Mutex<HashMap<String, Bytes>>>,
}

impl Container for ProbeContainer {
    fn info(&self) -> anyhow::Result<ContainerMetadata> {
        self.inner.info()
    }

    fn get_data(&self, name: String, range: Range<u64>) -> FutureResult<Option<Bytes>> {
        let get = self.inner.get_data(name, range);
        let max_read = Arc::clone(&self.max_read);
        Box::pin(async move {
            let data = get.await?;
            if let Some(bytes) = &data {
                max_read.fetch_max(bytes.len(), Ordering::Relaxed);
            }
            Ok(data)
        })
    }

    fn write_data(
        &self, name: String, data: Bytes, when: Option<Precondition>,
    ) -> FutureResult<Result<Etag, Option<Etag>>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            tokio::task::yield_now().await;
            inner.write_data(name, data, when).await
        })
    }

    fn list_objects(&self, prefix: String, after: Option<String>) -> FutureResult<Page> {
        self.inner.list_objects(prefix, after)
    }

    fn delete_object(
        &self, name: String, when: Option<Etag>,
    ) -> FutureResult<Result<(), Option<Etag>>> {
        self.inner.delete_object(name, when)
    }

    fn has_object(&self, name: String) -> FutureResult<bool> {
        self.inner.has_object(name)
    }

    fn object_info(&self, name: String) -> FutureResult<Option<ObjectMetadata>> {
        let info = self.inner.object_info(name.clone());
        let next = self.on_stat.lock().expect("on_stat lock").remove(&name);
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let meta = info.await?;
            if let Some(replacement) = next {
                inner.write_data(name, replacement, None).await?.expect("unconditional");
            }
            Ok(meta)
        })
    }
}
