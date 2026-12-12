//! An `omnia:websocket/incoming-handler` guest that sends each event's route
//! and deadline back to its sender, as text: the route, a space, and the
//! deadline's milliseconds since the Unix epoch.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::exports::websocket::incoming_handler::Guest;
use omnia_sdk::websocket::connections;
use omnia_sdk::websocket::types::{Client, Error, Event, Message};

struct WebSocket;
omnia_sdk::exports::websocket::export!(WebSocket);

impl Guest for WebSocket {
    async fn handle(event: Event) -> Result<(), Error> {
        let route = event.route.expect("the event carries a route");
        let deadline = event.deadline.expect("the host sets every event's deadline");
        let client = Client::connect("default".to_owned()).await?;
        let reply = Message::Text(format!("{route} {deadline}"));
        connections::send(&client, vec![event.connection], reply).await
    }
}
