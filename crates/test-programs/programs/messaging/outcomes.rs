//! A messaging guest whose `omnia_sdk` router fails each topic with its own
//! class of failure, so the host side can see the case each one settles as.
//!
//! - An order that does not decode is a `BadRequest`.
//! - A pricing call the upstream did not answer is a `BadGateway`.
//! - A refused ledger entry is a `ServerError`.
//! - A receipt the guest cannot encode is a `ServerError` under the host's
//!   code `invalid`.
//!
//! A topic named for a host error code relays its order to the broker on that
//! topic, which the suite's broker fails with that code, and passes the host's
//! error up.

use omnia_sdk::messaging::{self, Delivery, Message};
use omnia_sdk::{Context, Error, Handlers, Router};
use serde_json::Value;

messaging::export!(router);

const CODES: [&str; 6] = ["not-found", "denied", "invalid", "unsupported", "unavailable", "other"];

fn router() -> Router {
    let handlers = Handlers::new()
        .topic("orders", order)
        .topic_with("pricing", pricing, |delivery: &Delivery| Ok(delivery.clone()))
        .topic_with("ledger", ledger, |delivery: &Delivery| Ok(delivery.clone()))
        .topic_with("receipts", receipt, |delivery: &Delivery| Ok(delivery.clone()));
    CODES
        .into_iter()
        .fold(handlers, |handlers, code| {
            handlers.topic_with(code, relay, |delivery: &Delivery| Ok(delivery.clone()))
        })
        .into_router()
}

// the suite's order is not JSON, so the router refuses it before this runs
async fn order(_: Value) -> omnia_sdk::Result<()> {
    Ok(())
}

async fn pricing(_: Delivery) -> omnia_sdk::Result<()> {
    Err(Error::bad_gateway("unavailable", "the pricing service did not answer"))
}

async fn ledger(_: Context, _: Delivery) -> omnia_sdk::Result<()> {
    Err(Error::server_error("other", "the ledger refused the entry"))
}

async fn receipt(_: Delivery) -> omnia_sdk::Result<()> {
    Err(Error::server_error("invalid", "the receipt does not encode"))
}

async fn relay(delivery: Delivery) -> omnia_sdk::Result<()> {
    let topic = delivery.topic.expect("a routed delivery has a topic");
    messaging::default().await?.send(&topic, Message::new(delivery.payload)).await
}
