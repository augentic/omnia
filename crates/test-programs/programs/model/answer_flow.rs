//! What the backend answers reaches the guest over a chain of completions.
//!
//! - Without a check, a `format::schema` answer passes through as the
//!   backend produced it: the schema steers the provider, nothing gates.
//! - A backend-reported usage record is projected onto the guest reply.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::Request;
use test_programs::{VERDICT_SCHEMA, user, verdict_format};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    schema_answer().await;
    usage().await;
}

async fn schema_answer() {
    let request = Request::builder()
        .messages(vec![user("hi")])
        .format(verdict_format(VERDICT_SCHEMA))
        .build();

    let reply =
        request.complete().await.expect("the completion runs").expect("the answer passes through");
    assert_eq!(reply.answer, r#"{"verdict":"pass"}"#);
}

async fn usage() {
    let reply = Request::builder()
        .messages(vec![user("hi")])
        .build()
        .complete()
        .await
        .expect("the completion runs")
        .expect("canned answer carries usage");
    assert_eq!(reply.answer, "hi");

    let usage = reply.usage.expect("the backend reports usage");
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.reasoning_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens,
        ),
        (3, 5, Some(1), Some(2), None)
    );
}
