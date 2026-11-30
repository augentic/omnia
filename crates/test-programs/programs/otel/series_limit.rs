//! One counter added to under 2,001 label values, one past the most
//! attribute sets the host keeps for a metric.

#![cfg(target_arch = "wasm32")]

use opentelemetry::{KeyValue, global};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let labelled = global::meter("guest").u64_counter("labelled").build();
    for label in 0_i64..2_001 {
        labelled.add(1, &[KeyValue::new("label", label)]);
    }
}
