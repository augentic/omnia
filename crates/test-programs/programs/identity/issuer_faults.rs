//! A token server that never answers, then answers `503`, then `429`,
//! reaches the guest as `unavailable` each time: a `BadGateway`, not the
//! `ServerError` of an `other` failure.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::identity::{self, DEFAULT};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let identity = identity::open(DEFAULT).await.expect("open the default identity");

    for answer in ["no answer", "503", "429"] {
        let err = identity.token(&["read"]).await.expect_err(answer);
        assert_eq!((err.status().as_u16(), err.code()), (502, "unavailable"), "{answer}: {err}");
    }
}
