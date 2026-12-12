//! CRUD over one `agency` table in the `default` `omnia:sql` database, with
//! `$1`, `$2`, ... placeholders and rows decoded through `FromRow`.

#![cfg(target_arch = "wasm32")]

use anyhow::{Context, Result};
use axum::Json;
use axum::extract::Path;
use axum::routing::{delete, get};
use jiff::Timestamp;
use omnia_sdk::sql::{self, Database, FromRow};
use omnia_sdk::{Handlers, Router, conflict, not_found};
use serde::{Deserialize, Serialize};
use serde_json::json;

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new()
        .route("/agencies", get(list_agencies).post(create_agency))
        .route("/agencies/{id}", delete(delete_agency))
        .into_router()
}

#[omnia_sdk::otel::instrument]
async fn list_agencies() -> omnia_sdk::Result<Json<serde_json::Value>> {
    let database = database().await?;

    let agencies: Vec<Agency> = database
        .query_as(
            "SELECT agency_id, name, url, timezone, created_at FROM agency ORDER BY created_at DESC",
            sql::params![],
        )
        .await
        .context("executing query")?;

    Ok(Json(json!({ "agencies": agencies })))
}

#[omnia_sdk::otel::instrument]
async fn create_agency(
    Json(req): Json<CreateAgencyRequest>,
) -> omnia_sdk::Result<Json<serde_json::Value>> {
    let database = database().await?;

    let agency = Agency {
        agency_id: req.agency_id,
        name: req.name,
        url: req.url,
        timezone: req.timezone,
        created_at: Timestamp::now().strftime("%Y-%m-%d %H:%M:%S").to_string(),
    };

    // insert unless the id is taken
    let inserted = database
        .exec(
            "INSERT INTO agency (agency_id, name, url, timezone, created_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (agency_id) DO NOTHING",
            sql::params![
                agency.agency_id,
                agency.name.as_str(),
                agency.url.as_deref(),
                agency.timezone.as_deref(),
                agency.created_at.as_str(),
            ],
        )
        .await
        .context("inserting agency")?;
    if inserted == 0 {
        return Err(conflict!("agency {} already exists", agency.agency_id));
    }

    Ok(Json(json!({ "agency": agency })))
}

#[omnia_sdk::otel::instrument]
async fn delete_agency(Path(id): Path<i64>) -> omnia_sdk::Result<Json<serde_json::Value>> {
    let database = database().await?;

    let rows_affected = database
        .exec("DELETE FROM agency WHERE agency_id = $1", sql::params![id])
        .await
        .context("deleting agency")?;

    if rows_affected == 0 {
        return Err(not_found!("agency {id} not found"));
    }

    Ok(Json(json!({ "message": "agency deleted", "agency_id": id })))
}

// creates the schema per request, since each is handled by a fresh instance;
// fine for an example
async fn database() -> Result<Database> {
    let database = sql::default().await.context("opening the database")?;

    let create_agency = "CREATE TABLE IF NOT EXISTS agency (
        agency_id BIGINT PRIMARY KEY,
        name TEXT NOT NULL,
        url TEXT,
        timezone TEXT,
        created_at TEXT NOT NULL
    )";

    database.exec(create_agency, sql::params![]).await.context("creating agency table")?;

    Ok(database)
}

// Row mapping

#[derive(Debug, Clone, Serialize, FromRow)]
struct Agency {
    agency_id: i64,
    name: String,
    url: Option<String>,
    timezone: Option<String>,
    created_at: String,
}

// Request types

#[derive(Debug, Deserialize)]
struct CreateAgencyRequest {
    agency_id: i64,
    name: String,
    url: Option<String>,
    timezone: Option<String>,
}
