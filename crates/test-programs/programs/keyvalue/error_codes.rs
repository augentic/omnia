//! Every `omnia:keyvalue` error case reaches the guest as its own code: a
//! `BadGateway` for `unavailable`, and a `ServerError` for the rest. The
//! suite's faulting backend fails each by bucket name.

#![cfg(target_arch = "wasm32")]

use std::fmt::Debug;

use omnia_sdk::Result;
use omnia_sdk::keyvalue::store;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    for (bucket, status, code) in [
        ("denied", 500, "denied"),
        ("unsupported", 500, "unsupported"),
        ("unavailable", 502, "unavailable"),
        ("other", 500, "other"),
    ] {
        expect_code(get(bucket).await, status, code);
    }
}

async fn get(bucket: &str) -> Result<Option<String>> {
    store::open(bucket.to_owned()).await?.get_json("key").await
}

fn expect_code<T: Debug>(result: Result<T>, status: u16, code: &str) {
    match result {
        Ok(value) => panic!("returned {value:?}, not a `{code}` failure"),
        Err(err) => {
            assert_eq!((err.status().as_u16(), err.code()), (status, code), "{err}");
        }
    }
}
