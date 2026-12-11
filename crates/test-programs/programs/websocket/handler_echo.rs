//! Echoes WebSocket messages to their sender, and broadcasts unrouted ones.
//!
//! The `busy` route echoes only to the sender. Text marked `slow` pauses
//! before the echo.

#![cfg(target_arch = "wasm32")]

use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use omnia_sdk::exports::websocket::incoming_handler::Guest;
use omnia_sdk::websocket::types::{Client, Error, Event, Message};
use omnia_sdk::websocket::{broadcast, connections};

// long enough for the host to stop while the guest waits
const PAUSE: Duration = Duration::from_millis(300);

struct WebSocket;
omnia_sdk::exports::websocket::export!(WebSocket);

impl Guest for WebSocket {
    async fn handle(event: Event) -> Result<(), Error> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("after the epoch");
        let deadline = event.deadline.expect("the host sets every event's deadline");
        assert!(u128::from(deadline) > now.as_millis(), "a deadline ahead, in milliseconds");
        assert!(event.metadata.is_empty(), "no metadata: {:?}", event.metadata);
        if let Some(route) = &event.route {
            assert_eq!(route, "busy");
        }

        if matches!(&event.message, Message::Text(text) if text.is_empty()) {
            return Err(Error::Invalid("an empty message".to_owned()));
        }
        if matches!(&event.message, Message::Text(text) if text == "slow" || text.starts_with("slow:"))
        {
            thread::sleep(PAUSE);
        }

        let client = Client::connect("default".to_owned()).await?;
        assert!(
            connections::exists(&client, event.connection.clone()).await?,
            "the sender is open"
        );
        connections::send(&client, vec![event.connection.clone()], event.message.clone()).await?;
        if event.route.is_none() {
            broadcast::send(&client, event.message, vec![event.connection]).await?;
        }
        Ok(())
    }
}
