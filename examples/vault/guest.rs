//! Stores each POSTed body as a secret in the deployment's `default`
//! `omnia:vault` locker and reads it back by name.

#![cfg(target_arch = "wasm32")]

use anyhow::{Context, anyhow};
use axum::Json;
use axum::routing::post;
use bytes::Bytes;
use omnia_sdk::{Handlers, Router, vault};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", post(handler)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn handler(body: Bytes) -> omnia_sdk::Result<Json<Value>> {
    let locker = vault::default().await.context("opening the vault locker")?;

    locker.write("greeting", &body).await.context("storing the secret")?;

    let secret = locker
        .read("greeting")
        .await
        .context("reading the secret")?
        .ok_or_else(|| anyhow!("secret not found"))?;

    // report the secret's size, never its value
    tracing::debug!("read back a {}-byte secret", secret.len());
    Ok(Json(json!({ "stored": "greeting", "bytes": secret.len() })))
}
