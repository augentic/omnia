//! Every `omnia:identity` error case reaches the guest as its own code: a
//! `BadGateway` for `unavailable`, and a `ServerError` for the rest. The
//! suite's faulting backend fails `get-token` by identity name, and an
//! untyped failure keeps its message.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::Result;
use omnia_sdk::identity::{self, AccessToken};
use test_programs::{expect_code, fails_with};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    for (name, status, code) in [
        ("denied", 500, "denied"),
        ("invalid", 500, "invalid"),
        ("unsupported", 500, "unsupported"),
        ("unavailable", 502, "unavailable"),
    ] {
        expect_code(token(name).await, status, code);
    }

    let untyped = token("other").await.expect_err("the backend fails untyped");
    assert_eq!(untyped.status().as_u16(), 500, "{untyped}");
    fails_with(&untyped, "other", "an untyped backend failure");
}

async fn token(name: &str) -> Result<AccessToken> {
    identity::open(name).await?.token(&["read"]).await
}
