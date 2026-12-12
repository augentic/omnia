//! Requests an access token for one scope from the deployment's `default`
//! identity through `omnia:identity`.

#![cfg(target_arch = "wasm32")]

use anyhow::Context;
use axum::Json;
use axum::routing::get;
use omnia_sdk::{Handlers, Router, identity};
use serde_json::{Value, json};

const SCOPE: &str = "https://management.azure.com/.default";

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", get(handler)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn handler() -> omnia_sdk::Result<Json<Value>> {
    let credentials = identity::default().await.context("opening identity")?;

    let access_token = credentials.token(&[SCOPE]).await.context("getting access token")?;

    // Never print the token itself; report only enough to confirm success.
    tracing::info!(
        "access token acquired ({} chars, expires in {}s)",
        access_token.token.len(),
        access_token.expires_in().as_secs()
    );

    Ok(Json(json!({
        "message": "Hello, World!"
    })))
}
