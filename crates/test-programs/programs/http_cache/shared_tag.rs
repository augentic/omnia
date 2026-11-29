//! Requests under one entity-tag that differ elsewhere, through an
//! `HttpCache` over the `default` bucket.
//!
//! Each request after the first differs from an earlier one in its URL,
//! `Authorization`, another header, its method, or its body, and gets the
//! origin's answer to it. The first, sent again, is answered from the
//! bucket. The guest asserts each body it receives, and the suite asserts
//! which requests reached the origin.

#![cfg(target_arch = "wasm32")]

use bytes::Bytes;
use http::header::{ACCEPT_LANGUAGE, AUTHORIZATION, CACHE_CONTROL, ETAG, IF_NONE_MATCH};
use http::{HeaderName, HeaderValue, Method, Request, StatusCode};
use omnia_sdk::http::cache::HttpCache;
use omnia_sdk::keyvalue;

const TAG: &str = "\"shared\"";

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let bucket = keyvalue::open(keyvalue::DEFAULT).await.expect("open the default bucket");
    let cache = HttpCache::new(bucket);

    let first = || request(Method::GET, "shared", &[], b"");
    for (sent, body) in [
        (first(), "shared"),
        (request(Method::GET, "other", &[], b""), "other"),
        (request(Method::GET, "shared", &[(AUTHORIZATION, "Bearer second")], b""), "shared"),
        (request(Method::GET, "shared", &[(ACCEPT_LANGUAGE, "mi")], b""), "shared"),
        (request(Method::POST, "shared", &[], b""), "posted"),
        (request(Method::POST, "shared", &[], b"second"), "posted second"),
        (first(), "shared"),
    ] {
        let target = format!("{} {} {:?}", sent.method(), sent.uri(), sent.headers());
        let response = cache.fetch(sent).await;
        let response = response.unwrap_or_else(|err| panic!("fetching {target}: {err}"));
        assert_eq!(response.status(), StatusCode::OK, "{target}");
        assert_eq!(response.body(), body.as_bytes(), "{target}");
        assert_eq!(response.headers().get(ETAG), Some(&HeaderValue::from_static(TAG)), "{target}");
    }
}

fn request(
    method: Method, path: &str, headers: &[(HeaderName, &str)], body: &'static [u8],
) -> Request<Bytes> {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("https://origin.test/{path}"))
        .header(CACHE_CONTROL, "max-age=60")
        .header(IF_NONE_MATCH, TAG);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    request.body(Bytes::from_static(body)).expect("a valid request")
}
