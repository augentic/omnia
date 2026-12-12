//! Pub-sub, request-reply, and fan-out over `omnia:messaging`, on one router
//! that serves both the HTTP routes that start each pattern and the topics
//! that handle them.

#![cfg(target_arch = "wasm32")]

use std::time::Instant;

use anyhow::Context as _;
use axum::Json;
use axum::routing::post;
use bytes::Bytes;
use futures::future;
use omnia_sdk::messaging::{self, Delivery, Message};
use omnia_sdk::{Handlers, Router};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);
omnia_sdk::messaging::export!(router);

fn router() -> Router {
    Handlers::new()
        .route("/pub-sub", post(pub_sub))
        .route("/request-reply", post(request_reply))
        .topic("a", fan_out)
        .topic_with("b", fanned_out, |delivery: &Delivery| Ok(delivery.payload.clone()))
        .request_with("c", reply, |delivery: &Delivery| Ok(delivery.payload.clone()))
        .into_router()
}

async fn pub_sub(Json(body): Json<Value>) -> omnia_sdk::Result<Json<Value>> {
    let client = messaging::default().await.context("connect")?;
    let outgoing = Message::json(&body)?.with_key("example_key");
    client.send("a", outgoing).await.context("publishing to topic 'a'")?;

    Ok(Json(json!({"message": "message published"})))
}

async fn request_reply(body: Bytes) -> omnia_sdk::Result<Json<Value>> {
    let client = messaging::default().await.context("connect")?;
    let reply = client.request("c", Message::new(body), None).await.context("request-reply")?;

    Ok(Json(json!({"reply": String::from_utf8_lossy(&reply.data)})))
}

// each delivery on `a` publishes 1000 keyed messages to `b`
async fn fan_out(body: Value) -> omnia_sdk::Result<()> {
    tracing::debug!("received on topic 'a': {body}");
    let client = messaging::default().await.context("connect")?;
    let timer = Instant::now();

    // publish concurrently, stopping at the first failed send
    let sends = (0..1000).map(|i| {
        let keyed = Message::new(format!("topic a iteration {i}")).with_key(format!("key-{i}"));
        client.send("b", keyed)
    });
    future::try_join_all(sends).await.context("publishing to topic 'b'")?;

    tracing::info!("published 1000 messages in {} milliseconds", timer.elapsed().as_millis());
    Ok(())
}

async fn fanned_out(payload: Bytes) -> omnia_sdk::Result<()> {
    tracing::debug!("received on topic 'b': {}", String::from_utf8_lossy(&payload));
    Ok(())
}

// the router sends the returned message to the request's reply address
async fn reply(payload: Bytes) -> omnia_sdk::Result<Message> {
    let input = String::from_utf8_lossy(&payload);
    Ok(Message::new(format!("Hello from topic c | input: {input}")))
}
