//! A hand-bound `omnia:messaging` handler that adds one to a counter and
//! records one value on a histogram for each delivery. Each delivery runs in
//! a fresh instance, so each reports its own delta for the host to add up.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::messaging::types::{Delivery, Settle};
use opentelemetry::global;

struct Messaging;
omnia_sdk::exports::messaging::export!(Messaging);

impl omnia_sdk::exports::messaging::incoming_handler::Guest for Messaging {
    async fn handle(_delivery: Delivery) -> Result<(), Settle> {
        let meter = global::meter("guest");
        meter.u64_counter("deliveries").build().add(1, &[]);
        meter.f64_histogram("delivery_seconds").build().record(0.5, &[]);
        Ok(())
    }
}
