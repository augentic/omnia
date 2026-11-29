//! End-to-end tests for `omnia:docstore`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime against
//! the in-memory default. The guest asserts what it observes across the
//! boundary (and traps on failure); the host side asserts what persisted in
//! the shared store after the run.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use omnia::{Connect as _, ExitStatus};
use omnia_test::host::{Backends, Deployment, Run};
use omnia_wasi_docstore::{
    ConnectOptions, DocStoreClient, DocStoreDefault, Document, Error, Filter, FutureResult,
    QueryOpts, QueryResult, WasiDocStore,
};
use serde_json::{Value, json};

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_docstore!();

async fn run_guest(wasm: &str, backends: Backends) {
    let status = Deployment::new()
        .guest("guest", wasm)
        .run_host::<WasiDocStore, _>(backends)
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest `{wasm}` failed");
}

// `run_guest` with the guest's streams and the host's logs captured
async fn run_captured(wasm: &str, backends: Backends) -> Run {
    let captured = Deployment::new().guest("guest", wasm).captured();
    let run = captured
        .run_host::<WasiDocStore, _>(backends)
        .await
        .unwrap_or_else(|error| panic!("guest runs: {error:#}\n{}", captured.stderr()));
    assert_eq!(run.status, ExitStatus::SUCCESS, "guest `{wasm}` failed: {}", run.stderr);
    run
}

async fn declaring(collections: &[&str]) -> DocStoreDefault {
    let options = ConnectOptions {
        collections: collections.iter().map(|&collection| collection.to_owned()).collect(),
    };
    DocStoreDefault::connect_with(options).await.expect("in-memory docstore")
}

async fn body(docstore: &DocStoreDefault, collection: &str, id: &str) -> Option<Value> {
    let doc = docstore.get(collection.to_owned(), id.to_owned()).await.expect("get")?;
    assert_eq!(doc.id, id);
    Some(serde_json::from_slice(&doc.data).expect("JSON body"))
}

#[tokio::test]
async fn docstore_collection() {
    let docstore = declaring(&["docs", "query"]).await;
    let backends = Backends::defaults().await.docstore(docstore.clone());

    run_guest(test_programs::DOCSTORE_COLLECTION, backends).await;

    // Persisted state: the refused writes stored nothing and left the
    // documents they named unchanged.
    assert_eq!(body(&docstore, "docs", "a").await, Some(json!({"kind": "fruit", "rank": 4})));
    assert_eq!(body(&docstore, "docs", "lock").await, Some(json!({"held": true})));
    assert_eq!(body(&docstore, "docs", "b").await, None);
    assert_eq!(body(&docstore, "docs", "c").await, Some(json!({"n": 2})));
    for refused in ["raw", "array", "twice"] {
        assert_eq!(body(&docstore, "docs", refused).await, None, "`{refused}` was stored");
    }
    assert_eq!(body(&docstore, "query", "q1").await, None);
    assert_eq!(body(&docstore, "query", "n1000").await, Some(json!({"n": 1000})));
}

#[tokio::test]
async fn docstore_crud_query() {
    let docstore = declaring(&["items", "edges"]).await;
    let backends = Backends::defaults().await.docstore(docstore.clone());

    let run = run_captured(test_programs::DOCSTORE_CRUD_QUERY, backends).await;

    // Persisted state: the inserts landed, the overwrite and the upsert took,
    // and the deleted document is gone.
    assert_eq!(
        body(&docstore, "items", "a").await,
        Some(json!({"kind": "fruit", "rank": 3, "zone": "z1"}))
    );
    assert_eq!(body(&docstore, "items", "b").await, None);
    assert_eq!(
        body(&docstore, "items", "c").await,
        Some(json!({"kind": "veg", "rank": 9, "zone": "z2", "fresh": true}))
    );
    assert_eq!(body(&docstore, "items", "f").await, Some(json!({"kind": "veg", "rank": 0})));

    // the bodies the guest wrote and read, `fruit` in most, never reached the
    // host's logs
    assert!(run.logs.contains("wasi:cli/run exited"), "the host's logs: {}", run.logs);
    assert!(!run.logs.contains("fruit"), "a document body reached the host's logs");
}

#[tokio::test]
async fn docstore_document_db() {
    // the four `omnia_test::contract::document` collections, and the guest's own
    let docstore =
        declaring(&["insertexists", "portablequery", "filterlimits", "optionalquery", "atlimits"])
            .await;

    run_guest(test_programs::DOCSTORE_DOCUMENT_DB, Backends::defaults().await.docstore(docstore))
        .await;
}

// fails every call on a collection named for a kind with that kind,
// delegating any other collection, and records each collection a call
// reaches so the run's exchanges are pinned
#[derive(Clone, Debug)]
struct Faulting {
    inner: DocStoreDefault,
    collections: Arc<Mutex<Vec<String>>>,
}

impl Faulting {
    fn fault(&self, collection: &str) -> Option<anyhow::Error> {
        self.collections.lock().expect("called collections").push(collection.to_owned());
        let fault = match collection {
            "denied" => Error::Denied("denied by the suite".to_owned()).into(),
            "unsupported" => Error::Unsupported("unsupported by the suite".to_owned()).into(),
            "unavailable" => Error::Unavailable("unavailable in the suite".to_owned()).into(),
            "other" => anyhow::anyhow!("an untyped backend failure"),
            _ => return None,
        };
        Some(fault)
    }
}

impl DocStoreClient for Faulting {
    fn get(&self, collection: String, id: String) -> FutureResult<Option<Document>> {
        self.fault(&collection).map_or_else(|| self.inner.get(collection, id), failed)
    }

    fn insert(&self, collection: String, doc: Document) -> FutureResult<bool> {
        self.fault(&collection).map_or_else(|| self.inner.insert(collection, doc), failed)
    }

    fn put(&self, collection: String, doc: Document) -> FutureResult<()> {
        self.fault(&collection).map_or_else(|| self.inner.put(collection, doc), failed)
    }

    fn delete(&self, collection: String, id: String) -> FutureResult<bool> {
        self.fault(&collection).map_or_else(|| self.inner.delete(collection, id), failed)
    }

    fn query(
        &self, collection: String, filter: Filter, options: QueryOpts,
    ) -> FutureResult<QueryResult> {
        let fault = self.fault(&collection);
        fault.map_or_else(|| self.inner.query(collection, filter, options), failed)
    }
}

fn failed<T: 'static>(fault: anyhow::Error) -> FutureResult<T> {
    Box::pin(async move { Err(fault) })
}

#[tokio::test]
async fn docstore_error_codes() {
    let faulting = Faulting {
        inner: declaring(&["default"]).await,
        collections: Arc::default(),
    };
    let backends = Backends::defaults().await.docstore(faulting);

    let status = Deployment::new()
        .guest("guest", test_programs::DOCSTORE_ERROR_CODES)
        .run_host::<WasiDocStore, _>(backends.clone())
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest failed");

    // the host refuses the body before the backend sees it
    let collections = backends.docstore.collections.lock().expect("called collections").clone();
    assert_eq!(collections, ["undeclared", "denied", "unsupported", "unavailable", "other"]);
    assert_eq!(body(&backends.docstore.inner, "default", "raw").await, None);
}
