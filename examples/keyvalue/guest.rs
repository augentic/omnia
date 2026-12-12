//! Stores each POSTed body in an `omnia:keyvalue` bucket, then updates the
//! entry only while it holds the revision it was read at.

#![cfg(target_arch = "wasm32")]

use anyhow::Context;
use axum::Json;
use axum::routing::post;
use bytes::Bytes;
use omnia_sdk::{Handlers, Router, conflict, keyvalue};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", post(handler)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn handler(body: Bytes) -> omnia_sdk::Result<Json<Value>> {
    let bucket = keyvalue::open("omnia_bucket").await.context("opening bucket")?;

    bucket.write("my_key", &body, None).await.context("storing data")?;

    let res = bucket.get("my_key".to_string()).await.context("reading data")?;
    tracing::debug!("found entry: {res:?}");

    // Optimistic update: write only while the entry holds the revision it was
    // read at. A write that slips in between is a conflict carrying the entry
    // it left, so the one retry starts from that.
    let entry = res.context("`my_key` is missing")?;
    let update = |revision| bucket.compare_and_swap("my_key", Some(revision), b"updated", None);
    if let Err(conflict) = update(entry.revision).await.context("updating data")? {
        let current = conflict.current.context("`my_key` was deleted")?;
        if update(current.revision).await.context("retrying the update")?.is_err() {
            return Err(conflict!("the retried update lost its race too"));
        }
    }

    Ok(Json(json!({
        "message": "Hello, World!"
    })))
}
