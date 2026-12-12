//! CRUD on an `omnia:docstore` `stops` collection, plus one query endpoint
//! with filters, sorting, a limit, and cursor pagination.

#![cfg(target_arch = "wasm32")]

use anyhow::{Context, Result};
use axum::Json;
use axum::extract::{Path, Query};
use axum::routing::get;
use omnia_sdk::docstore::{self, Collection, Filter, SortField};
use omnia_sdk::{Handlers, Router, conflict, not_found};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new()
        .route("/stops", get(list_stops).post(create_stop))
        .route("/stops/{id}", get(get_stop).put(upsert_stop).delete(delete_stop))
        .into_router()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stop {
    stop_name: String,
    stop_lat: f64,
    stop_lon: f64,
    zone_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateStopRequest {
    id: String,
    #[serde(flatten)]
    stop: Stop,
}

#[derive(Debug, Deserialize)]
struct StopQuery {
    q: Option<String>,
    zone: Option<String>,
    min_lat: Option<f64>,
    max_lat: Option<f64>,
    limit: Option<u32>,
    continuation: Option<String>,
}

#[omnia_sdk::otel::instrument]
async fn create_stop(Json(req): Json<CreateStopRequest>) -> omnia_sdk::Result<Json<Value>> {
    if stops().await?.insert(&req.id, &req.stop).await.context("inserting stop")?.is_err() {
        return Err(conflict!("stop {} already exists", req.id));
    }
    Ok(Json(json!({ "stop": req.stop, "id": req.id })))
}

#[omnia_sdk::otel::instrument]
async fn get_stop(Path(id): Path<String>) -> omnia_sdk::Result<Json<Value>> {
    let stop: Stop = stops()
        .await?
        .get_json(&id)
        .await
        .context("fetching stop")?
        .ok_or_else(|| not_found!("stop {id} not found"))?;
    Ok(Json(json!({ "id": id, "stop": stop })))
}

#[omnia_sdk::otel::instrument]
async fn upsert_stop(
    Path(id): Path<String>, Json(stop): Json<Stop>,
) -> omnia_sdk::Result<Json<Value>> {
    stops().await?.upsert(&id, &stop).await.context("upserting stop")?;
    Ok(Json(json!({ "id": id, "stop": stop })))
}

#[omnia_sdk::otel::instrument]
async fn delete_stop(Path(id): Path<String>) -> omnia_sdk::Result<Json<Value>> {
    let removed = stops().await?.remove(&id).await.context("deleting stop")?;
    if !removed {
        return Err(not_found!("stop {id} not found"));
    }
    Ok(Json(json!({ "message": "stop deleted", "id": id })))
}

#[omnia_sdk::otel::instrument]
async fn list_stops(Query(p): Query<StopQuery>) -> omnia_sdk::Result<Json<Value>> {
    let mut filters = Vec::new();

    if let Some(q) = &p.q {
        filters.push(Filter::contains("stop_name", q));
    }
    if let Some(zone) = &p.zone {
        filters.push(Filter::eq("zone_id", zone.as_str()));
    }
    if let Some(v) = p.min_lat {
        filters.push(Filter::gte("stop_lat", v));
    }
    if let Some(v) = p.max_lat {
        filters.push(Filter::lte("stop_lat", v));
    }

    let query = docstore::Query::builder()
        .maybe_filter(Filter::all(filters))
        .order_by(vec![SortField::asc("stop_name")])
        .maybe_limit(p.limit)
        .maybe_after(p.continuation)
        .build();
    let page = stops().await?.find(&query).await.context("querying stops")?;

    let stops = page
        .documents
        .iter()
        .map(|doc| {
            let mut val: Value = doc.decode().context("deserializing document")?;
            if let Value::Object(ref mut m) = val {
                m.insert("id".to_string(), Value::String(doc.id.clone()));
            }
            Ok(val)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(json!({ "stops": stops, "continuation": page.next })))
}

async fn stops() -> Result<Collection> {
    docstore::open("stops").await.context("opening stops")
}
