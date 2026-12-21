//! Handler invocation and HTTP handler support contracts.

#![cfg(feature = "http")]

mod support;

use std::collections::BTreeMap;
use std::future::{Ready, ready};
use std::time::{Duration, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query};
use axum::middleware::from_fn;
use axum::routing::get;
use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use omnia_sdk::http::trace;
use omnia_sdk::messaging::Delivery;
use omnia_sdk::{Context, ErrorBody, Handlers, Metadata, Router, not_found};
use serde::{Deserialize, Serialize};
use tower::ServiceExt as _;

use self::support::{Spans, fields};

#[derive(Debug, Deserialize)]
struct EchoInput {
    name: String,
    count: Option<u32>,
}

#[derive(Debug, Serialize)]
struct EchoOutput {
    name: String,
    count: u32,
    request_id: Option<String>,
    correlation_id: Option<String>,
    causation_id: Option<String>,
    tenant: Option<String>,
}

#[derive(Serialize)]
struct Ids {
    metadata: Option<String>,
    context: Option<String>,
}

fn echo(context: Context, input: EchoInput) -> Ready<Result<EchoOutput, omnia_sdk::Error>> {
    ready(Ok(EchoOutput {
        name: input.name,
        count: input.count.unwrap_or(1),
        request_id: context.metadata.request_id,
        correlation_id: context.metadata.correlation_id,
        causation_id: context.metadata.causation_id,
        tenant: context.metadata.tenant,
    }))
}

async fn echo_route(
    context: Context, Query(input): Query<EchoInput>,
) -> Result<Json<EchoOutput>, omnia_sdk::Error> {
    echo(context, input).await.map(Json)
}

#[omnia_sdk::otel::instrument]
async fn instrumented() -> Json<&'static str> {
    Json("instrumented")
}

fn handlers() -> Handlers {
    Handlers::from([Handlers::new()
        .route("/echo", get(echo_route))
        .route("/instrumented", get(instrumented))
        .topic("echo", echo)])
}

fn router() -> Router {
    handlers().into_router().layer(from_fn(trace))
}

// named only by the `export!` macros, so a native build that drops the name
// fails `-D warnings` with `dead_code`
fn exported() -> Router {
    handlers().into_router()
}

omnia_sdk::http::export!(exported);
omnia_sdk::messaging::export!(exported);
omnia_sdk::websocket::export!(exported);
omnia_sdk::command::export!(exported);

async fn respond(router: impl Into<axum::Router>, request: Request<Body>) -> Response<Bytes> {
    let response = router.into().oneshot(request).await.expect("an axum router is infallible");
    let (parts, body) = response.into_parts();
    let body = body.collect().await.expect("the response body is whole").to_bytes();
    Response::from_parts(parts, body)
}

async fn send(
    router: impl Into<axum::Router>, request: Request<Body>,
) -> (StatusCode, serde_json::Value) {
    let response = respond(router, request).await;
    let value = serde_json::from_slice(response.body()).unwrap_or(serde_json::Value::Null);
    (response.status(), value)
}

async fn send_raw(
    router: axum::Router, request: Request<Body>,
) -> (StatusCode, Option<String>, String) {
    let response = respond(router, request).await;
    let content_type =
        response.headers().get(CONTENT_TYPE).map(|value| value.to_str().unwrap().to_owned());
    let body = String::from_utf8(response.body().to_vec()).expect("utf-8 body");
    (response.status(), content_type, body)
}

#[tokio::test]
async fn context_extractor() {
    let request = Request::get("/echo?name=plan&count=3")
        .header("x-request-id", "req-1")
        .header("x-correlation-id", "corr-1")
        .header("x-causation-id", "cause-1")
        .header("x-tenant", "acme")
        .body(Body::empty())
        .expect("build request");
    let (status, value) = send(router(), request).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["name"], "plan");
    assert_eq!(value["count"], 3);
    assert_eq!(value["request_id"], "req-1");
    assert_eq!(value["correlation_id"], "corr-1");
    assert_eq!(value["causation_id"], "cause-1");
    assert_eq!(value["tenant"], "acme");
}

// The extractor stands alone: without the `trace` layer it reads the headers itself.
#[tokio::test]
async fn extractor_no_trace() {
    let router = axum::Router::new().route("/echo", get(echo_route));
    let request = Request::get("/echo?name=plan")
        .header("x-request-id", "req-1")
        .body(Body::empty())
        .expect("build request");
    let (status, value) = send(router, request).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["request_id"], "req-1");
    assert_eq!(value["correlation_id"], "req-1");
}

fn is_minted_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

async fn ids(metadata: Metadata, context: Context) -> Json<Ids> {
    Json(Ids {
        metadata: metadata.request_id,
        context: context.metadata.request_id,
    })
}

// A request without an id gets one minted id, which the span, the `Metadata`
// extractor, and the `Context` extractor all carry.
#[tokio::test]
async fn missing_request_id() {
    let (spans, _guard) = Spans::install();
    let router = axum::Router::new().route("/ids", get(ids)).layer(from_fn(trace));
    let request = Request::get("/ids").body(Body::empty()).expect("build request");
    let (status, value) = send(router, request).await;

    assert_eq!(status, StatusCode::OK);
    let minted = value["metadata"].as_str().expect("request id is minted");
    assert!(is_minted_id(minted), "{minted:?} is not 32 lowercase hex chars");
    assert_eq!(value["context"], minted);
    assert!(spans.handler().contains(&("request_id".to_owned(), minted.to_owned())));
}

#[tokio::test]
async fn trace_span() {
    let (spans, _guard) = Spans::install();
    let request = Request::get("/echo?name=plan")
        .header("x-request-id", "req-1")
        .header("x-correlation-id", "corr-1")
        .body(Body::empty())
        .expect("build request");

    let (status, _) = send(router(), request).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        spans.handler(),
        fields([
            ("request_id", "req-1"),
            ("correlation_id", "corr-1"),
            ("method", "GET"),
            ("route", "/echo"),
        ])
    );
}

#[tokio::test]
async fn trace_route_template() {
    let (spans, _guard) = Spans::install();
    let router = axum::Router::new().route("/items/{id}", get(lookup)).layer(from_fn(trace));
    let request = Request::get("/items/42").body(Body::empty()).expect("build request");

    let (status, _) = send(router, request).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(spans.handler().contains(&("route".to_owned(), "/items/{id}".to_owned())));
}

#[tokio::test]
async fn trace_unmatched_path() {
    let (spans, _guard) = Spans::install();
    let request = Request::get("/missing")
        .header("x-request-id", "req-1")
        .header("x-correlation-id", "corr-1")
        .body(Body::empty())
        .expect("build request");

    let (status, _) = send(router(), request).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        spans.handler(),
        fields([("request_id", "req-1"), ("correlation_id", "corr-1"), ("method", "GET")])
    );
}

// The route's `Handler` bound holds the instrumented future to `Send` on a
// native target.
#[tokio::test]
async fn instrumented_handler() {
    let (spans, _guard) = Spans::install();
    let request = Request::get("/instrumented").body(Body::empty()).expect("build request");

    let (status, value) = send(router(), request).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, "instrumented");
    assert_eq!(spans.span("instrumented"), fields([]));
}

async fn lookup(Path(id): Path<String>) -> Result<Json<String>, omnia_sdk::Error> {
    Err(not_found!("no item {id}"))
}

#[tokio::test]
async fn error_body_json() {
    let router = axum::Router::new().route("/items/{id}", get(lookup));
    let request = Request::get("/items/42").body(Body::empty()).expect("build request");
    let (status, content_type, body) = send_raw(router, request).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(content_type.as_deref(), Some("application/json"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).expect("decode error body"),
        serde_json::json!({ "error": "not_found", "message": "no item 42" })
    );
}

#[test]
fn error_body_optional_detail() {
    let legacy = r#"{"error":"not_found","message":"no item 42"}"#;
    let body: ErrorBody = serde_json::from_str(legacy).expect("decode two-field body");
    assert_eq!(body.detail, None);

    let explicit_null = serde_json::json!({
        "error": "not_found",
        "message": "no item 42",
        "detail": null
    });
    let body: ErrorBody =
        serde_json::from_value(explicit_null.clone()).expect("decode null detail");
    assert_eq!(serde_json::to_value(body).expect("encode error body"), explicit_null);
}

#[test]
fn error_kinds() {
    use omnia_sdk::{Error, ErrorKind, bad_gateway, bad_request, conflict, server_error};

    for (error, kind, status, exit, code, permanent) in [
        (
            bad_request!("no name"),
            ErrorKind::BadRequest,
            StatusCode::BAD_REQUEST,
            1,
            "bad_request",
            true,
        ),
        (not_found!("no item"), ErrorKind::NotFound, StatusCode::NOT_FOUND, 2, "not_found", false),
        (conflict!("taken"), ErrorKind::Conflict, StatusCode::CONFLICT, 5, "conflict", true),
        (
            server_error!("full"),
            ErrorKind::ServerError,
            StatusCode::INTERNAL_SERVER_ERROR,
            3,
            "server_error",
            false,
        ),
        (
            bad_gateway!("silent"),
            ErrorKind::BadGateway,
            StatusCode::BAD_GATEWAY,
            4,
            "bad_gateway",
            false,
        ),
    ] {
        assert_eq!(error.kind(), kind, "{error}");
        assert_eq!(error.status(), status, "{error}");
        assert_eq!(error.exit_code(), exit, "{error}");
        assert_eq!(error.code(), code, "{error}");
        assert_eq!(error.is_permanent(), permanent, "{error}");
    }

    let quota = Error::new(ErrorKind::Conflict, "quota", "3 of 3 spent");
    assert_eq!(quota, Error::conflict("quota", format!("{} of {} spent", 3, 3)));
    assert_eq!(quota.to_string(), "3 of 3 spent");
}

#[test]
fn guest_raised_codes() {
    use omnia_sdk::Error;
    use omnia_sdk::websocket::types::Error as Wire;

    for (host, code) in
        [(Wire::Invalid("x".into()), "invalid"), (Wire::Unsupported("x".into()), "unsupported")]
    {
        let (host, guest) = (Error::from(host), Error::server_error(code, "x"));
        assert_eq!(host, guest, "{code}");
        assert!(host.is_permanent() && guest.is_permanent(), "{code}");
    }
}

#[test]
fn wrapped_error() {
    use omnia_sdk::bad_gateway;

    assert_eq!(bad_gateway!(not_found!("no item")).description(), "no item");
}

async fn save() -> Result<Json<serde_json::Value>, omnia_sdk::Error> {
    Err(anyhow::anyhow!("disk full").context("could not save"))?;
    Ok(Json(serde_json::json!({ "saved": true })))
}

#[tokio::test]
async fn anyhow_error_body() {
    let router = axum::Router::new().route("/save", get(save));
    let request = Request::get("/save").body(Body::empty()).expect("build request");
    let (status, content_type, body) = send_raw(router, request).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(content_type.as_deref(), Some("application/json"));
    let body: ErrorBody = serde_json::from_str(&body).expect("decode error body");
    assert_eq!(body.error, "server_error");
    assert!(body.message.contains("could not save"), "the context is kept: {}", body.message);
    assert!(body.message.contains("disk full"), "the cause is kept: {}", body.message);
}

#[test]
fn from_lookup_mints() {
    let first = Metadata::from_lookup(|_| None);
    let second = Metadata::from_lookup(|_| None);

    let request_id = first.request_id.as_deref().expect("request id is minted");
    assert!(is_minted_id(request_id));
    assert_eq!(first.correlation_id, first.request_id);
    assert_eq!(first.causation_id, None);
    assert_eq!(first.tenant, None);
    assert_eq!(first.deadline, None);
    assert_ne!(first.request_id, second.request_id);
    assert_eq!(Metadata::default().request_id, None);
}

#[test]
fn from_lookup_reads() {
    let metadata = Metadata::from_lookup(|name| match name {
        "request-id" => Some("req-1".to_owned()),
        "correlation-id" => Some("corr-1".to_owned()),
        "causation-id" => Some("cause-1".to_owned()),
        "tenant" => Some("acme".to_owned()),
        "deadline" => Some("1700000000123".to_owned()),
        _ => None,
    });

    assert_eq!(metadata.request_id.as_deref(), Some("req-1"));
    assert_eq!(metadata.correlation_id.as_deref(), Some("corr-1"));
    assert_eq!(metadata.causation_id.as_deref(), Some("cause-1"));
    assert_eq!(metadata.tenant.as_deref(), Some("acme"));
    assert_eq!(metadata.deadline, Some(UNIX_EPOCH + Duration::from_millis(1_700_000_000_123)));

    let unparseable = Metadata::from_lookup(|name| (name == "deadline").then(|| "soon".to_owned()));
    assert_eq!(unparseable.deadline, None);
}

#[tokio::test]
async fn route_and_topic() {
    let router = router();
    let request = Request::get("/echo?name=both").body(Body::empty()).expect("build request");

    let response = respond(router.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);

    router
        .handle(Delivery::new("echo", br#"{"name":"both"}"#))
        .await
        .expect("router dispatches delivery");
}

// Every interface shares the one `omnia:types` error, so one table covers
// every capability's failures. A typed outcome is the caller's to act on.
#[tokio::test]
async fn capability_errors() {
    use omnia_sdk::keyvalue::types::Error as Wire;
    use omnia_sdk::model::{Budget, Exhausted};
    use omnia_sdk::plugins::Conflict;
    use omnia_sdk::vcs::{Diverged, Occupied, Unmerged};

    // A topic or subcommand finds a typed outcome by searching its handler's
    // source chain, so each one goes through that search.
    fn chained<E>(outcome: E) -> omnia_sdk::Error
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        anyhow::Error::from(outcome).into()
    }

    async fn route(Path(kind): Path<String>) -> Result<Json<()>, omnia_sdk::Error> {
        let occupied = || Occupied {
            detail: "work".into(),
        };
        match kind.as_str() {
            "not-found" => Err(Wire::NotFound("no model `slow`".into()))?,
            "denied" => Err(Wire::Denied("no key".into()))?,
            "invalid" => Err(Wire::Invalid("no messages".into()))?,
            "unsupported" => Err(Wire::Unsupported("no effort".into()))?,
            "unavailable" => Err(Wire::Unavailable("rate limited".into()))?,
            "other" => Err(Wire::Other("bridge gone".into()))?,
            "exhausted" => Err(chained(Exhausted {
                budget: Budget::Tokens,
                detail: "4096 tokens".into(),
                usage: None,
            })),
            "conflict" => Err(chained(Conflict {
                found: "sha256:ab".into(),
                current: None,
            })),
            "occupied" => Err(chained(occupied())),
            "diverged" => Err(chained(Diverged {
                current: Some("abc".into()),
            })),
            "conflicts" => Err(chained(Unmerged::Conflicts(vec!["Cargo.lock".into()]))),
            "pending" => Err(chained(Unmerged::Pending(vec!["a.rs".into(), "b.md".into()]))),
            "wire-context" => {
                Err(anyhow::Error::from(Wire::Unavailable("store down".into())).context("read"))?
            }
            "outcome-context" => Err(anyhow::Error::from(occupied()).context("add"))?,
            _ => Ok(Json(())),
        }
    }

    let router = axum::Router::new().route("/err/{kind}", get(route));

    for (case, expected_status, expected_code, expected_message) in [
        ("not-found", StatusCode::INTERNAL_SERVER_ERROR, "not-found", "no model `slow`"),
        ("denied", StatusCode::INTERNAL_SERVER_ERROR, "denied", "no key"),
        ("invalid", StatusCode::INTERNAL_SERVER_ERROR, "invalid", "no messages"),
        ("unsupported", StatusCode::INTERNAL_SERVER_ERROR, "unsupported", "no effort"),
        ("unavailable", StatusCode::BAD_GATEWAY, "unavailable", "rate limited"),
        ("other", StatusCode::INTERNAL_SERVER_ERROR, "other", "bridge gone"),
        (
            "exhausted",
            StatusCode::BAD_REQUEST,
            "exhausted",
            "the tokens budget is exhausted: 4096 tokens",
        ),
        (
            "conflict",
            StatusCode::CONFLICT,
            "conflict",
            "the bytes hash to sha256:ab, not the pinned digest",
        ),
        ("occupied", StatusCode::CONFLICT, "occupied", "the place is occupied: work"),
        (
            "diverged",
            StatusCode::CONFLICT,
            "diverged",
            "the remote's bookmark holds commits the push does not, last seen at abc",
        ),
        ("conflicts", StatusCode::CONFLICT, "conflicts", "the merge left conflicts in Cargo.lock"),
        (
            "pending",
            StatusCode::CONFLICT,
            "pending",
            "the working copy holds pending changes in a.rs, b.md",
        ),
        ("wire-context", StatusCode::BAD_GATEWAY, "unavailable", "read: store down"),
        ("outcome-context", StatusCode::CONFLICT, "occupied", "add: the place is occupied: work"),
    ] {
        let request =
            Request::get(format!("/err/{case}")).body(Body::empty()).expect("build request");
        let (status, _, body) = send_raw(router.clone(), request).await;
        assert_eq!(status, expected_status, "{case}");
        let body: ErrorBody = serde_json::from_str(&body).expect("decode error body");
        assert_eq!(body.error, expected_code, "{case}");
        assert_eq!(body.message, expected_message, "{case}");
    }
}

// The wire form of a built request is asserted from a guest in the
// `wasi-http` suite. These are the parts no wire shows.
#[test]
fn bearer_token() {
    let request = omnia_sdk::http::get("https://origin.example/")
        .bearer("t0ken")
        .build()
        .expect("a valid request");

    let logged = format!("{:?}", request.headers());
    assert!(!logged.contains("t0ken"), "{logged}");
}

#[test]
fn explicit_content_type() {
    let request = omnia_sdk::http::patch("https://origin.example/orders/1")
        .header(CONTENT_TYPE, "application/merge-patch+json")
        .json(&serde_json::json!({ "quantity": 3 }))
        .build()
        .expect("a valid request");

    assert_eq!(request.headers()[CONTENT_TYPE], "application/merge-patch+json");
}

#[test]
fn unparseable_parts() {
    let origin = "https://origin.example/";
    for (case, builder) in [
        ("uri", omnia_sdk::http::get("not a uri")),
        ("header", omnia_sdk::http::get(origin).header("x-probe", "line\nbreak")),
        ("bearer", omnia_sdk::http::get(origin).bearer("line\nbreak")),
        ("json", omnia_sdk::http::post(origin).json(&BTreeMap::from([((1, 2), 3)]))),
    ] {
        let err = builder.build().expect_err(case);
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR, "{case}");
        assert_eq!(err.code(), "invalid", "{case}");
    }
}
