//! Outbound GETs under a `hosts` grant of `prices.test:443` and
//! `quotes.test:80`.
//!
//! `prices.test` over `https` and `quotes.test` over `http` answer on
//! their default ports. Their other ports and `other.test` are
//! `http-request-denied`.

use http::{Method, Request, StatusCode};
use wasip3::http::types::ErrorCode;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let response = omnia_sdk::http::send(get("https://prices.test/items/7"))
        .await
        .expect("`prices.test` is granted");
    assert_eq!(response.status(), StatusCode::OK);

    let response = omnia_sdk::http::send(get("http://quotes.test/items/7"))
        .await
        .expect("`quotes.test` over `http` is granted");
    assert_eq!(response.status(), StatusCode::OK);

    for url in [
        "https://other.test/items/7",
        "http://prices.test/items/7",
        "https://prices.test:8443/items/7",
        "https://quotes.test/items/7",
    ] {
        let error = omnia_sdk::http::send(get(url)).await.expect_err("outside the grant");
        let code = error.downcast_ref::<ErrorCode>().expect("a wasi:http error code");
        assert!(matches!(code, ErrorCode::HttpRequestDenied), "`{url}` got {code:?}");
    }
}

fn get(url: &str) -> Request<String> {
    Request::builder().method(Method::GET).uri(url).body(String::new()).expect("request")
}
