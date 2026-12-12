//! A text completion of a system prompt and two user turns answers `second`,
//! with no usage: the last user turn under the echo default, or a script
//! answering `second`.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::Request;
use test_programs::user;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let reply = Request::builder()
        .system("be terse")
        .messages(vec![user("hi"), user("second")])
        .build()
        .complete()
        .await
        .expect("the completion runs")
        .expect("echo answers");
    assert_eq!(reply.answer, "second");
    assert!(reply.usage.is_none());
}
