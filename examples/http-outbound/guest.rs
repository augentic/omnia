//! Fetches `{UPSTREAM_URL}/resource` from inside a handler, either relaying
//! the origin's response as it comes or caching it in the `default`
//! `omnia:keyvalue` bucket through `HttpCache`.

#![cfg(target_arch = "wasm32")]

use axum::body::Body;
use axum::response::IntoResponse;
use axum::routing::get;
use http::header::{CACHE_CONTROL, IF_NONE_MATCH};
use omnia_sdk::http::cache::HttpCache;
use omnia_sdk::{Handlers, Router, config, keyvalue};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/proxy", get(proxy)).route("/cached", get(cached)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn proxy() -> omnia_sdk::Result<impl IntoResponse> {
    let request = http::Request::get(resource().await?).body(String::new())?;
    let response = omnia_sdk::http::send(request).await?;
    let (parts, body) = response.into_parts();

    Ok(http::Response::from_parts(parts, Body::from(body)))
}

#[omnia_sdk::otel::instrument]
async fn cached() -> omnia_sdk::Result<impl IntoResponse> {
    let request = omnia_sdk::http::get(resource().await?)
        .header(CACHE_CONTROL, "max-age=300")
        .header(IF_NONE_MATCH, "\"v1\"")
        .build()?;

    let bucket = keyvalue::default().await?;
    let response = HttpCache::new(bucket).fetch(request).await?;
    let (parts, body) = response.into_parts();

    Ok(http::Response::from_parts(parts, Body::from(body)))
}

async fn resource() -> omnia_sdk::Result<String> {
    let upstream: String = config::require("UPSTREAM_URL").await?;
    Ok(format!("{upstream}/resource"))
}
