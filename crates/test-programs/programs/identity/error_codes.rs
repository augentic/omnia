//! Every `omnia:identity` error case reaches the guest as its own code: a
//! `BadGateway` for `unavailable`, and a `ServerError` for the rest. The
//! suite's faulting backend fails `get-token` by identity name, and an
//! untyped failure keeps its message.

#![cfg(target_arch = "wasm32")]

use std::fmt::Debug;

use omnia_sdk::identity::{self, AccessToken};
use omnia_sdk::{Error, Result};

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

    let untyped = expect_code(token("other").await, 500, "other");
    assert!(untyped.description().contains("an untyped backend failure"), "{untyped}");
}

async fn token(name: &str) -> Result<AccessToken> {
    identity::open(name).await?.token(&["read"]).await
}

fn expect_code<T: Debug>(result: Result<T>, status: u16, code: &str) -> Error {
    match result {
        Ok(value) => panic!("returned {value:?}, not a `{code}` failure"),
        Err(err) => {
            assert_eq!((err.status().as_u16(), err.code()), (status, code), "{err}");
            err
        }
    }
}
