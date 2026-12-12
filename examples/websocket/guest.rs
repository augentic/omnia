//! Broadcasts each POSTed message to every connected WebSocket client through
//! `omnia:websocket`, and prints the events clients send.

#![cfg(target_arch = "wasm32")]

use axum::Json;
use axum::routing::post;
use omnia_sdk::websocket::types::Error;
use omnia_sdk::websocket::{self, Event, Message};
use omnia_sdk::{Handlers, Router};
use serde_json::{Value, json};

omnia_sdk::http::export!(router);

fn router() -> Router {
    Handlers::new().route("/", post(send_message)).into_router()
}

#[omnia_sdk::otel::instrument]
async fn send_message(message: String) -> omnia_sdk::Result<Json<Value>> {
    let client = websocket::default().await?;
    client.broadcast(Message::Text(message), &[]).await?;

    Ok(Json(json!({
        "message": "event sent"
    })))
}

struct WebSocket;
omnia_sdk::exports::websocket::export!(WebSocket);

impl omnia_sdk::exports::websocket::incoming_handler::Guest for WebSocket {
    async fn handle(event: Event) -> Result<(), Error> {
        tracing::info!("received event: {event:?}");
        Ok(())
    }
}
