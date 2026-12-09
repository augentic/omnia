//! The host bounds the commands a guest receives, whatever the backend
//! reports.
//!
//! - Past 256 runs, the guest receives the latest 256.
//! - A run's output is cut to its last 4 KiB, on a character boundary.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::Request;
use test_programs::user;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let reply = Request::builder()
        .messages(vec![user("hi")])
        .observe(true)
        .build()
        .complete()
        .await
        .expect("the completion runs")
        .expect("the model answers");
    let commands = reply.commands;

    assert_eq!(commands.len(), 256);
    assert_eq!(commands[0].command, "run 1");
    let last = &commands[255];
    assert_eq!(last.command, "run 256");

    // the 4 KiB cut falls inside a two-byte character, so the tail starts after it
    assert_eq!(last.output, "b".repeat(4095));
}
