//! The host's limits end a completion, not the guest handler, under one
//! settings value: a tool-call budget of one and a 4-byte cap on model-bound
//! text.
//!
//! - A second tool call ends the completion as `exhausted`.
//! - A tool's output, a tool's failure and a check's correction over the cap
//!   each fail the completion as `invalid`.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::{Budget, Question, Request};
use test_programs::{Verdict, fails_with, lookup, user};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let request = Request::builder().messages(vec![user("hi")]).tools(vec![lookup()]).build();
    let mut calls = 0;
    let exhausted = request
        .complete_with(|_call| {
            calls += 1;
            async { Ok::<_, String>("42".to_owned()) }
        })
        .await
        .expect("the completion runs")
        .expect_err("the second call exceeds the budget");
    assert_eq!(calls, 1, "only the budgeted call reaches the guest handler");
    assert_eq!(exhausted.budget, Budget::ToolCalls, "unexpected: {exhausted:?}");
    assert!(exhausted.detail.contains("budget of 1 exhausted"), "unexpected: {exhausted:?}");

    for (kind, outcome) in [("result", Ok("hello")), ("failure", Err("oops!"))] {
        let request = Request::builder().messages(vec![user("hi")]).tools(vec![lookup()]).build();
        let error = request
            .complete_with(|_call| async move { outcome.map(str::to_owned).map_err(str::to_owned) })
            .await
            .expect_err("oversize text fails the completion");
        fails_with(&error, "invalid", &format!("{kind} of 5 bytes exceeds the 4-byte cap"));
    }

    let error = Question::<Verdict>::new("verdict")
        .ask("judge this", None, Verdict::passing)
        .await
        .expect_err("the correction exceeds the cap");
    fails_with(&error, "invalid", "exceeds the 4-byte cap");
}
