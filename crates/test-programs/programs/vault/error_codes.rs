//! Every `omnia:vault` error case reaches the guest as its own code: a
//! `BadGateway` for `unavailable`, and a `ServerError` for the rest. The
//! suite's faulting backend fails `get` by locker name.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::Result;
use omnia_sdk::vault::store;
use test_programs::expect_code;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    for (name, status, code) in [
        ("denied", 500, "denied"),
        ("invalid", 500, "invalid"),
        ("unsupported", 500, "unsupported"),
        ("unavailable", 502, "unavailable"),
        ("other", 500, "other"),
    ] {
        expect_code(get(name).await, status, code);
    }
}

async fn get(locker: &str) -> Result<Option<Vec<u8>>> {
    Ok(store::open(locker.to_owned()).await?.get("token".to_owned()).await?)
}
