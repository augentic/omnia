//! A secret the host seeded is readable.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::vault::locker::Locker;
use omnia_sdk::vault::store;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let locker = store::open("locker".to_owned()).await.expect("open");

    assert_eq!(value(&locker, "seeded").await.as_deref(), Some(&b"from-host"[..]));
}

async fn value(locker: &Locker, name: &str) -> Option<Vec<u8>> {
    let value = locker.get(name.to_owned()).await;
    value.unwrap_or_else(|err| panic!("get `{name}`: {err:?}"))
}
