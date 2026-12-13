//! A router guest whose WebSocket handler echoes each text message to its
//! sender behind the event's route, and fails a message of `fail` as a bad
//! request.

use omnia_sdk::websocket::{self, Event, Message};
use omnia_sdk::{Context, Handlers, Router, bad_request};

omnia_sdk::websocket::export!(router);

fn router() -> Router {
    Handlers::new().websocket(echo).into_router()
}

async fn echo(context: Context, event: Event) -> omnia_sdk::Result<()> {
    assert!(context.metadata.deadline.is_some(), "the context carries the event's deadline");
    let Message::Text(text) = event.message else {
        return Err(bad_request!("a binary message"));
    };
    if text == "fail" {
        return Err(bad_request!("refused `fail`"));
    }

    let route = event.route.unwrap_or_default();
    let client = websocket::default().await?;
    client.send(&[&event.connection], Message::Text(format!("{route} {text}"))).await
}
