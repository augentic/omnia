//! A messaging guest whose `incoming-handler` export loops for ever without
//! pausing, so the host side can pin the bounds on a guest that only
//! computes: the guest timeout, which only the epoch can enforce, and an
//! instruction budget.

#![cfg(target_arch = "wasm32")]

use std::hint::black_box;

use omnia_sdk::exports::messaging::incoming_handler::Guest;
use omnia_sdk::messaging::types::{Delivery, Settle};

struct Messaging;
omnia_sdk::exports::messaging::export!(Messaging);

impl Guest for Messaging {
    async fn handle(_delivery: Delivery) -> Result<(), Settle> {
        let mut spins = 0_u64;
        loop {
            spins = black_box(spins.wrapping_add(1));
        }
    }
}
