//! A command guest that **imports** `omnia:model` and drives one completion
//! session when the host calls `wasi:cli/run`.
//!
//! It uses the `omnia-sdk` helpers: a tool-less schema completion, lending the
//! `.` mount through `grants.workspace` when the host preopened one.

use omnia_sdk::model::{Exhausted, Format, Message, Reply, Request, Schema};
use wasip3::filesystem::preopens;

omnia_sdk::command::export!(run);

// a tool-less schema completion, lending the `.` mount when the host preopened one
async fn run() {
    let workspace =
        preopens::get_directories().iter().any(|(_, name)| name == ".").then(|| ".".to_owned());

    let request = Request::builder()
        .system("a terse code reviewer")
        .messages(vec![Message::user(
            "decide whether the change is acceptable\n\nthe diff adds a bounds check",
        )])
        .format(Format::Schema(Schema {
            name: "verdict".to_owned(),
            schema: r#"{"type":"object"}"#.to_owned(),
        }))
        .maybe_workspace(workspace)
        .build();

    println!("{}", render(request.complete().await));
}

fn render(outcome: omnia_sdk::Result<Result<Reply, Exhausted>>) -> String {
    match outcome {
        Ok(Ok(reply)) => reply.answer,
        Ok(Err(exhausted)) => format!("no answer: {exhausted}"),
        Err(error) => format!("error: {error:?}"),
    }
}
