//! A keyed message through the `omnia_sdk` messaging API. The command sends
//! one typed, keyed message built with the `Message` helpers. The incoming
//! handler routes the delivery through a `Handlers` router and asserts the
//! key and content type arrive as `Delivery::key` and
//! `Delivery::content_type` beside the message's metadata entry, and the
//! address a reply answers as `Delivery::reply_to`. It also asserts its
//! context carries the host's deadline, still ahead, rather than the
//! `Deadline` entry the delivery arrived with, which reaches it as sent. The
//! router then replies `handled` to that address.

#![cfg(target_arch = "wasm32")]

use std::time::SystemTime;

use omnia_sdk::messaging::types::{Client, Message};
use omnia_sdk::messaging::{self, DEFAULT, Delivery, producer};
use omnia_sdk::{Context, Handlers, Router};

omnia_sdk::command::export!(scenario);
messaging::export!(router);

async fn scenario() {
    let client = Client::connect(DEFAULT.to_owned()).await.expect("connect");
    let message = Message::new(b"order-7")
        .with_content_type("text/plain")
        .with_key("customer-7")
        .with_metadata("tenant", "acme");
    producer::send(&client, "orders".to_owned(), message).await.expect("send");
}

// the decoder hands the handler the whole delivery, key included
fn router() -> Router {
    Handlers::new()
        .request_with("orders", received, |delivery: &Delivery| Ok(delivery.clone()))
        .into_router()
}

async fn received(context: Context, delivery: Delivery) -> omnia_sdk::Result<Message> {
    assert_eq!(delivery.topic.as_deref(), Some("orders"));
    assert_eq!(&delivery.payload[..], b"order-7");
    assert_eq!(delivery.content_type.as_deref(), Some("text/plain"));
    assert_eq!(delivery.key.as_deref(), Some("customer-7"));
    let mut metadata = delivery.metadata;
    metadata.sort_unstable();
    assert_eq!(
        metadata,
        [("Deadline".to_owned(), "1".to_owned()), ("tenant".to_owned(), "acme".to_owned())]
    );
    assert_eq!(delivery.reply_to.as_deref(), Some("orders.reply"));
    assert!(
        delivery.position.is_none()
            && delivery.attempt.is_none()
            && delivery.published_at.is_none(),
        "the in-memory broker stores no position, count, or time"
    );
    let deadline = context.metadata.deadline.expect("the host sets every delivery's deadline");
    assert!(deadline > SystemTime::now(), "the deadline is the host's, not the delivery's");
    Ok(Message::new(b"handled"))
}
