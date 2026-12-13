//! One `omnia:messaging/request-reply` call from a command guest. The default
//! backend serves no request-reply, so the request fails with `unsupported`.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::messaging::request_reply;
use omnia_sdk::messaging::types::{Client, Error, Message};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let client = Client::connect("default".to_owned()).await.expect("connect");

    let refused =
        request_reply::request(&client, "ping".to_owned(), Message::new(b"ping"), None).await;

    assert!(
        matches!(&refused, Err(Error::Unsupported(detail)) if detail.contains("request-reply")),
        "expected `unsupported` naming request-reply, got {refused:?}"
    );
}
