//! Records metrics and spans through both the `tracing` API and the native
//! OpenTelemetry API, which `omnia:otel` exports with the host's own.

#![cfg(target_arch = "wasm32")]

use axum::Json;
use axum::routing::post;
use omnia_sdk::{Handlers, Router};
use opentelemetry::trace::{TraceContextExt, Tracer};
use opentelemetry::{KeyValue, global};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", post(otel_example_handler)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn otel_example_handler(Json(body): Json<Value>) -> omnia_sdk::Result<Json<Value>> {
    // tracing-based metrics
    tracing::info!(monotonic_counter.tracing_counter = 1, key1 = "value 1");
    tracing::info!(gauge.tracing_gauge = 1);

    // opentelemetry metrics api
    let meter = global::meter("my_meter");
    let counter = meter.u64_counter("otel_counter").build();
    counter.add(1, &[KeyValue::new("key1", "value 1")]);

    // opentelemetry spans
    let tracer = global::tracer("basic");
    tracer.in_span("main-operation", |cx| {
        let span = cx.span();
        span.set_attribute(KeyValue::new("my-attribute", "my-value"));
        span.add_event("main span event", vec![KeyValue::new("foo", "1")]);

        tracer.in_span("child-operation", |cx| {
            cx.span().add_event("sub span event", vec![KeyValue::new("bar", "1")]);
        });

        tracing::info_span!("child info span").in_scope(|| {
            tracing::info!("info event");
        });
    });

    tracing::info!("handling request: {body:?}");
    Ok(Json(json!({
        "message": "Hello, World!",
        "request": body
    })))
}
