//! A `wasi:http/handler` guest behind `http::export!` and plain axum
//! handlers: the one route echoes a `message` taken from
//! the JSON body (POST) or the query string (GET), alongside the request id
//! and deadline the `Context` extractor carried in, the deadline in
//! milliseconds since the Unix epoch. Middleware first asserts the host's
//! request normalisation reached it: scheme and authority filled from `Host`.
//! Every answer sets a session cookie.

#![cfg(target_arch = "wasm32")]

use std::time::UNIX_EPOCH;

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, Query};
use axum::http::header::SET_COOKIE;
use axum::http::uri::Authority;
use axum::http::{HeaderValue, Request};
use axum::middleware::{map_request, map_response};
use axum::response::Response;
use axum::routing::get;
use omnia_sdk::{Context, Error, http};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Input {
    message: String,
}

#[derive(Serialize)]
struct Echo {
    message: String,
    request_id: String,
    deadline: Option<u64>,
}

http::export!(router);

fn router() -> Router {
    Router::new()
        .route("/echo", get(echo_get).post(echo_post))
        .layer(map_request(check_uri))
        .layer(map_response(set_session))
}

async fn check_uri(request: Request<Body>) -> Request<Body> {
    assert_eq!(request.uri().scheme_str(), Some("http"));
    assert_eq!(request.uri().authority().map(Authority::as_str), Some("echo.test"));
    request
}

async fn set_session(mut response: Response) -> Response {
    let cookie = HeaderValue::from_static("session=session-secret-marker");
    response.headers_mut().insert(SET_COOKIE, cookie);
    response
}

async fn echo_get(context: Context, Query(input): Query<Input>) -> Result<Json<Echo>, Error> {
    echo(input, context)
}

async fn echo_post(context: Context, Json(input): Json<Input>) -> Result<Json<Echo>, Error> {
    echo(input, context)
}

fn echo(input: Input, context: Context) -> Result<Json<Echo>, Error> {
    let request_id = context.metadata.request_id.expect("http metadata always carries an id");
    let deadline = context.metadata.deadline.map(|deadline| {
        let since_epoch = deadline.duration_since(UNIX_EPOCH).expect("deadline after the epoch");
        u64::try_from(since_epoch.as_millis()).expect("deadline fits in u64 milliseconds")
    });
    Ok(Json(Echo {
        message: input.message,
        request_id,
        deadline,
    }))
}
