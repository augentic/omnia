//! Relays each message a WebSocket client sends to every other connected
//! client through `omnia:websocket`.

use omnia_sdk::websocket::{self, Event};
use omnia_sdk::{Handlers, Router};

omnia_sdk::websocket::export!(router);

fn router() -> Router {
    Handlers::new().websocket(relay).into_router()
}

async fn relay(event: Event) -> omnia_sdk::Result<()> {
    let client = websocket::default().await?;
    client.broadcast(event.message, &[&event.connection]).await
}
