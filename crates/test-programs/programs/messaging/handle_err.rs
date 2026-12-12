//! A messaging guest whose `incoming-handler` export releases every delivery
//! it is handed, naming the topic and asking for a delay, so the host side
//! can tell a guest's settlement from a trap. A delivery on `slow` instead
//! sleeps two seconds and succeeds, so the host side can pin the wall-clock
//! bound on a hung handler and on one that returns as the bound expires.

#![cfg(target_arch = "wasm32")]

use std::time::Duration;

use omnia_sdk::exports::messaging::incoming_handler::Guest;
use omnia_sdk::messaging::types::{Delivery, Release, Settle};

struct Messaging;
omnia_sdk::exports::messaging::export!(Messaging);

impl Guest for Messaging {
    async fn handle(delivery: Delivery) -> Result<(), Settle> {
        if delivery.topic == "slow" {
            // `thread::sleep` waits on WASI 0.3's async `wait-for`, which the
            // async-typed `handle` may block on, so the fiber suspends and the
            // host's timeout lands; a busy loop would not be cancellable
            // without the epoch
            std::thread::sleep(Duration::from_secs(2));
            return Ok(());
        }
        Err(Settle::Release(Release {
            reason: format!("released {}", delivery.topic),
            delay_ms: Some(250),
        }))
    }
}
