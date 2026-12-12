//! The host-injected `read`/`write`/`list` tools act only on a lent
//! workspace, and only as far as its mount allows.
//!
//! - Without a lend, the tools refuse to run.
//! - Lending the writable `.` mount lets the backend drive every tool.
//! - Lending the read-only `ro` mount lets the backend read, but its write
//!   is refused.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::Request;
use test_programs::{fails_with, user};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let error = Request::builder()
        .messages(vec![user("hi")])
        .build()
        .complete()
        .await
        .expect_err("workspace tools require a grant");
    fails_with(&error, "other", "requires grants.workspace");

    let reply = Request::builder()
        .messages(vec![user("workspace")])
        .workspace(".")
        .build()
        .complete()
        .await
        .expect("the completion runs")
        .expect("workspace tools answer");
    assert_eq!(reply.answer, "done");

    let error = Request::builder()
        .messages(vec![user("hi")])
        .workspace("ro")
        .build()
        .complete()
        .await
        .expect_err("write against a read-only mount fails");
    fails_with(&error, "other", "read-only");
}
