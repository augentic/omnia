//! Stores each POSTed body as an object in an `omnia:blobstore` container and
//! answers with the object read back.

#![cfg(target_arch = "wasm32")]

use anyhow::{Context, anyhow};
use axum::Json;
use axum::routing::post;
use bytes::Bytes;
use omnia_sdk::{Handlers, Router, blobstore};
use serde_json::Value;

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", post(handler)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn handler(body: Bytes) -> omnia_sdk::Result<Json<Value>> {
    // store the request body as an object
    let container = blobstore::create("container").await.context("creating container")?;
    container.write("request", &body).await.context("writing data")?;

    // read the object back
    let data = container
        .read("request")
        .await
        .context("reading data")?
        .ok_or_else(|| anyhow!("object not found"))?;

    let response = serde_json::from_slice::<Value>(&data).context("deserializing data")?;
    Ok(Json(response))
}
