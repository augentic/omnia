//! The commands a backend's worker ran reach the guest in the reply, over
//! the raw bindings, the SDK request and a typed question alike, only where
//! the request asks for them.
//!
//! - Every run arrives in the order the backend reported it, failed ones
//!   included.
//! - A run with no observed exit code, or one that started outside the
//!   lend, arrives with `none` in that field.
//! - A directory the backend reports that is not a subpath arrives as
//!   `none`.
//! - A request that does not ask gets no commands, even where the backend
//!   recorded runs.
//! - A request that asks, where the worker ran nothing, gets no commands.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::{Question, Reply, Request, completion, types};
use omnia_sdk::wit_stream;
use test_programs::{Verdict, raw_model, raw_request, user};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    raw().await;
    assert_runs(&request(true).await);
    question().await;

    let unasked = request(false).await;
    assert!(unasked.commands.is_empty(), "commands nobody asked for: {unasked:?}");

    let idle = request(true).await;
    assert!(idle.commands.is_empty(), "the worker ran nothing: {idle:?}");
}

async fn raw() {
    let model = raw_model().await;
    let (results, results_rx) = wit_stream::new();
    let request = completion::Request {
        observe: true,
        ..raw_request(vec![], types::Grants { workspace: None })
    };
    let completion::Session { calls, reply } =
        model.complete(request, results_rx).await.expect("session opens");
    let reply = reply.await.expect("the completion runs").expect("the model answers");
    drop((calls, results));
    assert_runs(&reply);
}

async fn request(observe: bool) -> Reply {
    Request::builder()
        .messages(vec![user("hi")])
        .observe(observe)
        .build()
        .complete()
        .await
        .expect("the completion runs")
        .expect("the model answers")
}

async fn question() {
    let (verdict, reply) = Question::<Verdict>::new("verdict")
        .observe()
        .ask_with_reply("judge this", None, Verdict::passing)
        .await
        .expect("the question runs")
        .expect("the candidate passes the check");
    assert_eq!(verdict.verdict, "pass");
    assert_runs(&reply);
}

// the runs each asking turn of the scripted backend reports
#[track_caller]
fn assert_runs(reply: &Reply) {
    let runs: Vec<_> = reply
        .commands
        .iter()
        .map(|run| {
            (run.command.as_str(), run.directory.as_deref(), run.exit_status, run.output.as_str())
        })
        .collect();
    assert_eq!(
        runs,
        [
            ("cargo test", Some(""), Some(0), "test result: ok"),
            ("cargo clippy", Some("crates/sdk"), Some(1), "error: unused import"),
            ("cargo build", None, None, "Compiling"),
            ("ls", None, Some(0), "Cargo.toml"),
        ]
    );
}
