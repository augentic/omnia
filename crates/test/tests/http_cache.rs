//! End-to-end tests for `HttpCache`: each program under
//! `crates/test-programs/programs/http_cache` runs as a real guest component
//! through the omnia runtime. It fetches from a [`MatchedHttp`] origin and
//! caches in a keyvalue store that, like NATS, refuses a key that is not
//! portable. The guest asserts the responses and refusals it sees; this side
//! asserts what reached the origin and what the bucket kept.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{
    ACCEPT_LANGUAGE, AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, ETAG,
    IF_NONE_MATCH, VARY,
};
use http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use omnia::{ExitStatus, Provides};
use omnia_sdk::http::cache::store_key;
use omnia_test::host::{Backends, Deployment, MatchedHttp};
use omnia_wasi_http::WasiHttp;
use omnia_wasi_keyvalue::{
    Bucket, Entry, Error, FutureResult, KeyValueClient, KeyValueDefault, Lifetime, Precondition,
    Revision, WasiKeyValue,
};
use omnia_wasi_otel::WasiOtel;
use serde_json::{Value, json};

test_programs::foreach_http_cache!();

// the `Authorization` the `headers` guest sends
const CREDENTIALS: &str = "Bearer guest";

#[tokio::test]
async fn http_cache_headers() {
    let origin = headers_origin();
    let backends = Backends::defaults().await;
    let store = Strict(backends.keyvalue.clone());
    let backends = backends.keyvalue(store).http(origin.clone());

    run_guest(test_programs::HTTP_CACHE_HEADERS, backends.clone()).await;

    // one request per miss, and none for a hit or a refused directive
    let requests = origin.requests();
    let paths: Vec<_> = requests.iter().map(|request| request.uri.path()).collect();
    assert_eq!(
        paths,
        [
            "/hit",
            "/refresh",
            "/refresh",
            "/multiline",
            "/bypass",
            "/revalidate",
            "/no-store",
            "/error",
            "/partial",
            "/corrupt",
            "/namespaced",
            "/plain",
            "/unknown",
            "/unknown",
            "/json",
            "/authorized",
            "/authorized",
            "/authorized",
            "/public",
            "/s-maxage",
            "/must-revalidate",
            "/private",
            "/private",
            "/private",
            "/no-store-response",
            "/no-store-response",
            "/no-store-response",
            "/no-cache-response",
            "/no-cache-response",
            "/no-cache-response",
            "/vary-star",
            "/vary-star",
            "/vary-star",
        ]
    );

    // the cache owns conditional semantics, so the origin never answers a 304
    // in place of the resource; only a request it does not act on goes as sent
    let conditional: Vec<_> = requests
        .iter()
        .filter_map(|request| {
            let etag = request.headers.get(IF_NONE_MATCH)?;
            Some((request.uri.path(), etag.as_bytes()))
        })
        .collect();
    assert_eq!(
        conditional,
        [("/plain", b"\"plain\"".as_slice()), ("/unknown", b"\"unknown\"".as_slice())]
    );

    // what the bucket holds for a request, and the envelope the crate writes
    // there as JSON
    let stored = async |request: &Request<Bytes>| {
        let stored = backends.state(&store_key(request)).await;
        stored.map(|bytes| String::from_utf8(bytes).expect("a UTF-8 entry"))
    };
    let envelope = async |request: &Request<Bytes>| -> Value {
        let stored = stored(request).await;
        let stored = stored.unwrap_or_else(|| panic!("no entry for {}", request.uri()));
        serde_json::from_str(&stored).expect("an envelope is JSON")
    };

    // the miss stored the stamped response, every header value as bytes
    let miss = envelope(&tagged("hit", "\"v1\"")).await;
    assert_eq!(miss["status"], 200);
    assert_eq!(miss["body"], json!(b"payload"));
    let headers = miss["headers"].as_array().expect("an envelope's headers");
    assert!(headers.contains(&json!(["etag", b"\"v1\""])), "{headers:?}");

    // a refresh over one line or two and a corrupt entry hold the origin's
    // response, and a namespaced etag is stored under its portable key
    for (path, etag) in [
        ("refresh", "\"refresh\""),
        ("multiline", "\"multiline\""),
        ("corrupt", "\"corrupt\""),
        ("namespaced", "\"fleet:route=1&stop=2\""),
    ] {
        assert_eq!(envelope(&tagged(path, etag)).await["status"], 200, "{path}");
    }

    // a bypass and a revalidation leave the entry they found
    assert_eq!(stored(&tagged("bypass", "\"bypass\"")).await.as_deref(), Some("existing"));
    assert_eq!(stored(&tagged("revalidate", "\"revalidate\"")).await.as_deref(), Some("stale"));

    for path in ["no-store", "error", "partial", "plain", "unknown", "bad"] {
        assert_eq!(stored(&tagged(path, &format!("\"{path}\""))).await, None, "{path}");
    }

    // a restricted response is stored only through `keep_restricted`, and an
    // authorised one the origin marks shareable without it
    assert_eq!(stored(&authorized("authorized", "\"authorized\"")).await, None);
    assert!(stored(&authorized("authorized", "\"authorized-kept\"")).await.is_some());
    for path in ["private", "no-store-response", "no-cache-response", "vary-star"] {
        assert_eq!(stored(&tagged(path, &format!("\"{path}\""))).await, None, "{path}");
        assert!(stored(&tagged(path, &format!("\"{path}-kept\""))).await.is_some(), "{path}");
    }
    for path in ["public", "s-maxage", "must-revalidate"] {
        assert!(stored(&authorized(path, &format!("\"{path}\""))).await.is_some(), "{path}");
    }
}

#[tokio::test]
async fn http_cache_shared_tag() {
    let answer = |body: &'static [u8]| Response::new(Bytes::from_static(body));
    let origin = MatchedHttp::default()
        .on(Method::GET, "https://origin.test/shared", answer(b"shared"))
        .on(Method::GET, "https://origin.test/other", answer(b"other"))
        .on_matching(
            Method::POST,
            "https://origin.test/shared",
            <[u8]>::is_empty,
            answer(b"posted"),
        )
        .on_matching(
            Method::POST,
            "https://origin.test/shared",
            |body: &[u8]| body == b"second",
            answer(b"posted second"),
        );
    let backends = Backends::defaults().await;
    let store = Strict(backends.keyvalue.clone());
    let backends = backends.keyvalue(store).http(origin.clone());

    run_guest(test_programs::HTTP_CACHE_SHARED_TAG, backends).await;

    // every request but the first one sent again reached the origin as sent
    let requests = origin.requests();
    let sent: Vec<_> = requests
        .iter()
        .map(|request| {
            let header = |name: HeaderName| {
                request.headers.get(name).map(|value| value.to_str().expect("an ASCII header"))
            };
            let body = std::str::from_utf8(&request.body).expect("a UTF-8 body");
            let path = request.uri.path();
            (request.method.as_str(), path, header(AUTHORIZATION), header(ACCEPT_LANGUAGE), body)
        })
        .collect();
    assert_eq!(
        sent,
        [
            ("GET", "/shared", None, None, ""),
            ("GET", "/other", None, None, ""),
            ("GET", "/shared", Some("Bearer second"), None, ""),
            ("GET", "/shared", None, Some("mi"), ""),
            ("POST", "/shared", None, None, ""),
            ("POST", "/shared", None, None, "second"),
        ]
    );
}

#[tokio::test]
async fn http_cache_outage() {
    let origin = origin(&[("outage", StatusCode::OK, &[])]);
    let backends = Backends::defaults().await;
    let store = Strict(backends.keyvalue.clone());
    let backends = backends.keyvalue(store).http(origin.clone());

    run_guest(test_programs::HTTP_CACHE_OUTAGE, backends).await;

    let paths: Vec<_> =
        origin.requests().iter().map(|request| request.uri.path().to_owned()).collect();
    assert_eq!(paths, ["/outage", "/outage"]);
}

async fn run_guest<B>(wasm: &str, backends: B)
where
    B: Provides<WasiHttp> + Provides<WasiKeyValue> + Provides<WasiOtel>,
{
    let status = Deployment::new()
        .guest("guest", wasm)
        .run(backends, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiKeyValue>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest `{wasm}` failed");
}

// the origin of the `headers` guest, one path per scenario
fn headers_origin() -> MatchedHttp {
    origin(&[
        ("hit", StatusCode::OK, &[]),
        ("refresh", StatusCode::OK, &[]),
        ("multiline", StatusCode::OK, &[]),
        ("bypass", StatusCode::OK, &[]),
        ("revalidate", StatusCode::OK, &[]),
        ("no-store", StatusCode::OK, &[]),
        ("error", StatusCode::INTERNAL_SERVER_ERROR, &[]),
        ("partial", StatusCode::PARTIAL_CONTENT, &[]),
        ("corrupt", StatusCode::OK, &[]),
        ("namespaced", StatusCode::OK, &[]),
        ("plain", StatusCode::OK, &[]),
        ("unknown", StatusCode::OK, &[]),
        ("authorized", StatusCode::OK, &[]),
        ("public", StatusCode::OK, &[(CACHE_CONTROL, "public, max-age=60")]),
        ("s-maxage", StatusCode::OK, &[(CACHE_CONTROL, "s-maxage=60")]),
        ("must-revalidate", StatusCode::OK, &[(CACHE_CONTROL, "max-age=60, must-revalidate")]),
        ("private", StatusCode::OK, &[(CACHE_CONTROL, "max-age=60, Private")]),
        ("no-store-response", StatusCode::OK, &[(CACHE_CONTROL, "no-store")]),
        ("no-cache-response", StatusCode::OK, &[(CACHE_CONTROL, "no-cache=\"set-cookie\"")]),
        ("vary-star", StatusCode::OK, &[(VARY, "accept, *")]),
    ])
    .on(
        Method::GET,
        "https://origin.test/json",
        Response::new(Bytes::from_static(br#"{"payload":true}"#)),
    )
}

// a path the origin answers, with its status and any headers of its own
type Route<'a> = (&'a str, StatusCode, &'a [(HeaderName, &'a str)]);

// an origin answering `GET https://origin.test/<path>` with its status and
// headers, its own `ETag` so stamping shows, and a header value outside ASCII
fn origin(routes: &[Route]) -> MatchedHttp {
    routes.iter().fold(MatchedHttp::default(), |origin, (path, status, extra)| {
        let mut response = Response::new(Bytes::from_static(b"payload"));
        *response.status_mut() = *status;
        let headers = response.headers_mut();
        headers.insert(ETAG, HeaderValue::from_static("\"origin\""));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        let disposition = HeaderValue::from_bytes(b"attachment; filename=\"r\xE9sum\xE9.pdf\"");
        headers.insert(CONTENT_DISPOSITION, disposition.expect("an obs-text header value"));
        for (name, value) in *extra {
            headers.insert(name, HeaderValue::from_str(value).expect("a header value"));
        }
        origin.on(Method::GET, format!("https://origin.test/{path}"), response)
    })
}

// the request a `headers` scenario sends to `path` under `etag`, less the
// `Cache-Control` no key holds
fn tagged(path: &str, etag: &str) -> Request<Bytes> {
    Request::get(format!("https://origin.test/{path}"))
        .header(IF_NONE_MATCH, etag)
        .body(Bytes::new())
        .expect("a valid request")
}

// the same, sent with the guest's credentials
fn authorized(path: &str, etag: &str) -> Request<Bytes> {
    let mut request = tagged(path, etag);
    request.headers_mut().insert(AUTHORIZATION, HeaderValue::from_static(CREDENTIALS));
    request
}

// a keyvalue store that refuses a key that is not portable, and whose
// `broken` bucket fails every call
#[derive(Clone, Debug)]
struct Strict(KeyValueDefault);

impl KeyValueClient for Strict {
    fn open_bucket(&self, identifier: String) -> FutureResult<Arc<dyn Bucket>> {
        if identifier == "broken" {
            return Box::pin(async { Ok(Arc::new(Broken) as Arc<dyn Bucket>) });
        }
        let opening = self.0.open_bucket(identifier);
        Box::pin(async move { Ok(Arc::new(Portable(opening.await?)) as Arc<dyn Bucket>) })
    }
}

#[derive(Debug)]
struct Portable(Arc<dyn Bucket>);

impl Bucket for Portable {
    fn get(&self, key: String) -> FutureResult<Option<Entry>> {
        refused(&key).unwrap_or_else(|| self.0.get(key))
    }

    fn set(
        &self, key: String, value: Vec<u8>, lifetime: Lifetime, when: Option<Precondition>,
    ) -> FutureResult<Result<Revision, Option<Entry>>> {
        refused(&key).unwrap_or_else(|| self.0.set(key, value, lifetime, when))
    }

    fn delete(
        &self, key: String, when: Option<Revision>,
    ) -> FutureResult<Result<(), Option<Entry>>> {
        refused(&key).unwrap_or_else(|| self.0.delete(key, when))
    }

    fn exists(&self, key: String) -> FutureResult<bool> {
        refused(&key).unwrap_or_else(|| self.0.exists(key))
    }

    fn keys(&self) -> FutureResult<Vec<String>> {
        self.0.keys()
    }

    fn increment(&self, key: String, delta: i64, ttl: Option<Duration>) -> FutureResult<i64> {
        refused(&key).unwrap_or_else(|| self.0.increment(key, delta, ttl))
    }
}

fn refused<T: Send + 'static>(key: &str) -> Option<FutureResult<T>> {
    let portable = key.len() <= 255
        && key.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        });
    if portable {
        return None;
    }
    let error = Error::Invalid(format!("`{key}` is not a portable key"));
    Some(Box::pin(async move { Err(error.into()) }))
}

#[derive(Debug)]
struct Broken;

impl Broken {
    fn outage<T: Send + 'static>() -> FutureResult<T> {
        Box::pin(async { Err(Error::Unavailable("the suite's store is down".to_owned()).into()) })
    }
}

impl Bucket for Broken {
    fn get(&self, _key: String) -> FutureResult<Option<Entry>> {
        Self::outage()
    }

    fn set(
        &self, _key: String, _value: Vec<u8>, _lifetime: Lifetime, _when: Option<Precondition>,
    ) -> FutureResult<Result<Revision, Option<Entry>>> {
        Self::outage()
    }

    fn delete(
        &self, _key: String, _when: Option<Revision>,
    ) -> FutureResult<Result<(), Option<Entry>>> {
        Self::outage()
    }

    fn exists(&self, _key: String) -> FutureResult<bool> {
        Self::outage()
    }

    fn keys(&self) -> FutureResult<Vec<String>> {
        Self::outage()
    }

    fn increment(&self, _key: String, _delta: i64, _ttl: Option<Duration>) -> FutureResult<i64> {
        Self::outage()
    }
}
