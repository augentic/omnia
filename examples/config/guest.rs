//! Lists the configuration variables `omnia:config` serves.

#![cfg(target_arch = "wasm32")]

use axum::Json;
use axum::routing::get;
use omnia_sdk::config::entries;
use omnia_sdk::{Handlers, Router};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", get(config_get)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn config_get() -> omnia_sdk::Result<Json<Value>> {
    let page = entries::list(String::new(), None, None).await?;

    Ok(Json(json!({
        "config": page.entries
    })))
}
