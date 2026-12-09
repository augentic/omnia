//! A backend that cannot observe its worker refuses a request that asks for
//! its commands as `unsupported` at the call, over the raw bindings, the SDK
//! request and a typed question alike, and still serves one that does not.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::{Question, Request, completion, types};
use omnia_sdk::wit_stream;
use test_programs::{Verdict, fails_with, raw_model, raw_request, user};

omnia_sdk::command::export!(scenario);

const REFUSAL: &str = "does not report the commands its worker runs";

async fn scenario() {
    let model = raw_model().await;
    let (_results, results_rx) = wit_stream::new();
    let request = completion::Request {
        observe: true,
        ..raw_request(vec![], types::Grants { workspace: None })
    };
    let Err(error) = model.complete(request, results_rx).await else {
        panic!("a request that observes commands is refused");
    };
    assert!(
        matches!(error, types::Error::Unsupported(ref detail) if detail.contains(REFUSAL)),
        "unexpected: {error:?}"
    );

    let request = Request::builder().messages(vec![user("hi")]).observe(true).build();
    let error = request.complete().await.expect_err("the request is refused");
    fails_with(&error, "unsupported", REFUSAL);

    let error = Question::<Verdict>::new("verdict")
        .observe()
        .ask_with_reply("judge this", None, Verdict::passing)
        .await
        .expect_err("the question is refused");
    fails_with(&error, "unsupported", REFUSAL);

    let reply = Request::builder()
        .messages(vec![user("hi")])
        .build()
        .complete()
        .await
        .expect("a request that does not observe runs")
        .expect("the model answers");
    assert_eq!(reply.answer, "hi");
    assert!(reply.commands.is_empty(), "commands nobody asked for: {reply:?}");
}
