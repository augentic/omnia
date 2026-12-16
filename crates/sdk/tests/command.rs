//! Command façade contracts: the verbosity flags, the failure envelope,
//! completions, the projector, the router's subcommands, and the exit
//! boundary.

#![cfg(feature = "command")]

mod support;

use std::borrow::Cow;
use std::fmt;
use std::future::{Ready, ready};

use clap::{Args, Parser, Subcommand};
use omnia_sdk::command::{
    Command, Failure, Format, IntoExit, Render, Response, Shell, USAGE_EXIT, Verbosity, completions,
};
use omnia_sdk::{Context, Handlers, Metadata, bad_request, not_found};
use serde::{Deserialize, Serialize};
use serde_json::json;

use self::support::{Spans, fields};

#[derive(Debug, Parser)]
#[command(
    name = "app",
    bin_name = "app",
    version = "1.2.3",
    about = "Greets people",
    subcommand_required = true
)]
struct App {
    #[arg(long, default_value = "text", global = true)]
    format: Format,

    #[command(flatten)]
    verbosity: Verbosity,

    #[command(subcommand)]
    verb: Verb,
}

#[derive(Debug, Subcommand)]
enum Verb {
    Greet { name: String },
    Completions { shell: Shell },
}

/// Greet someone by name.
#[derive(Args, Debug, Deserialize)]
struct Greet {
    /// Who to greet
    name: String,
}

#[derive(Debug, Serialize)]
struct Greeting {
    text: String,
}

impl Render for Greeting {
    fn render(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        writeln!(out, "{}", self.text)
    }
}

#[derive(Args, Debug, Deserialize)]
struct Lookup {
    id: String,
}

#[test]
fn format_encode() {
    let greeting = Greeting {
        text: "hello, ada".to_string(),
    };

    let text = Format::Text.encode(&greeting);
    assert_eq!(text.media_type, "text/plain; charset=utf-8");
    assert_eq!(text.bytes, b"hello, ada\n");

    let json = Format::Json.encode(&greeting);
    assert_eq!(json.media_type, "application/json");
    let json = String::from_utf8(json.bytes).expect("json is utf-8");
    assert!(json.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).expect("decode json"),
        serde_json::json!({ "text": "hello, ada" })
    );
}

// The flags are global: they parse before and after the verb, every
// repetition counts, and the pair is refused.
#[test]
fn verbosity_flags() {
    let verbose = App::try_parse_from(["app", "--format", "json", "-vv", "greet", "ada"])
        .expect("`-vv` parses");
    assert_eq!(verbose.verbosity, Verbosity { verbose: 2, quiet: 0 });
    assert_eq!(verbose.format, Format::Json);
    assert!(matches!(verbose.verb, Verb::Greet { name } if name == "ada"));

    let quiet = App::try_parse_from(["app", "greet", "ada", "--quiet", "-q"])
        .expect("`--quiet -q` parses after the verb");
    assert_eq!(quiet.verbosity, Verbosity { verbose: 0, quiet: 2 });

    let conflict = App::try_parse_from(["app", "greet", "ada", "-v", "-q"])
        .expect_err("`-v` beside `-q` is a usage error");
    assert!(conflict.use_stderr());
}

// The flattened `Verbosity` docs stay out of the grammar's own about text.
#[test]
fn verbosity_help() {
    let help = App::try_parse_from(["app", "--help"]).expect_err("help is clap's own outcome");
    let text = help.render().to_string();

    assert!(text.contains("-v, --verbose"), "{text}");
    assert!(text.contains("-q, --quiet"), "{text}");
    assert!(text.starts_with("Greets people"), "{text}");
    assert!(<App as clap::CommandFactory>::command().get_long_about().is_none());
}

#[test]
fn failure_json() {
    let plain = Failure::from(not_found!("no item 42"));
    assert_eq!(plain.exit_code(), 2);
    assert_eq!(plain.hint(), None);
    assert_eq!(
        serde_json::to_value(&plain).expect("envelope serializes"),
        serde_json::json!({ "error": "not_found", "message": "no item 42", "exit-code": 2 })
    );

    let hinted = Failure::from(bad_request!("name is required")).with_hint("pass --name");
    assert_eq!(hinted.body().error, "bad_request");
    assert_eq!(
        serde_json::to_value(&hinted).expect("envelope serializes"),
        serde_json::json!({
            "error": "bad_request",
            "message": "name is required",
            "exit-code": 1,
            "hint": "pass --name"
        })
    );
}

#[test]
fn failure_detail() {
    let error = not_found!("no item 42");
    let detail = json!({ "checks": [{ "name": "count", "status": "failed" }] });
    let plain = Failure::from(error.clone());
    let detailed = Failure::from(error.with_detail(detail.clone()));

    let encoded = Format::Json.encode(&detailed);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&encoded.bytes).expect("decode envelope"),
        json!({
            "error": "not_found",
            "message": "no item 42",
            "detail": detail,
            "exit-code": 2
        })
    );
    assert_eq!(Format::Text.encode(&detailed).bytes, Format::Text.encode(&plain).bytes);
}

#[test]
fn failure_text() {
    let failure = Failure::from(not_found!("no item 42")).with_hint("run `app list`");

    let mut text = String::new();
    failure.render(&mut text).expect("a String sink never fails");
    assert_eq!(text, "error[not_found]: no item 42\nhint: run `app list`\n");

    let encoded = Format::Text.encode(&failure);
    assert_eq!(encoded.bytes, text.into_bytes());
}

#[test]
fn failure_from_anyhow() {
    let foreign = Failure::from(anyhow::anyhow!("disk on fire"));
    assert_eq!(foreign.error().code(), "server_error");
    assert_eq!(foreign.exit_code(), 3);

    let domain = Failure::from(anyhow::Error::from(not_found!("gone")));
    assert_eq!(domain.exit_code(), 2);
}

#[tokio::test]
async fn detail_from_anyhow() {
    async fn handler((): ()) -> Result<Greeting, omnia_sdk::Error> {
        let error = anyhow::Error::from(not_found!("no item 42").with_detail(json!(42)));
        Err(error.context("looking up the item").into())
    }

    let metadata = Metadata::default();
    let response = Command::new(&metadata, Format::Json).call(handler, ()).await;
    let body = stderr_json(&response);

    assert_eq!(body["message"], "looking up the item: no item 42");
    assert_eq!(body["detail"], 42);
}

#[test]
fn completions_bash() {
    let response = completions::<App>(Shell::Bash, "app");

    assert_eq!(response.exit, 0);
    assert_eq!(response.stderr, b"");
    let script = String::from_utf8(response.stdout).expect("completion script is utf-8");
    assert!(script.contains("_app"));
    assert!(script.contains("greet"));
    assert!(script.contains("--verbose"), "the flattened verbosity flags complete");
    assert!(script.contains("--quiet"));
}

#[test]
fn into_exit() {
    assert_eq!(Response::success("").into_exit(), Ok(()));
    assert_eq!(Response::failure("", 2).into_exit(), Err(2));
    assert_eq!(Response::failure("", USAGE_EXIT).into_exit(), Err(64));
}

fn greet(input: Greet) -> Ready<Result<Greeting, omnia_sdk::Error>> {
    let Greet { name } = input;
    ready(Ok(Greeting {
        text: format!("hello, {name}"),
    }))
}

fn lookup(input: Lookup) -> Ready<Result<Greeting, omnia_sdk::Error>> {
    let Lookup { id } = input;
    ready(Err(not_found!("no item {id}")))
}

fn reject(_input: Greet) -> Ready<Result<Greeting, omnia_sdk::Error>> {
    ready(Err(bad_request!("name is required")))
}

fn ping((): ()) -> Ready<Result<Greeting, omnia_sdk::Error>> {
    ready(Ok(Greeting {
        text: "pong".to_string(),
    }))
}

fn whoami(context: Context, (): ()) -> Ready<Result<Greeting, omnia_sdk::Error>> {
    let request_id = context.metadata.request_id.unwrap_or_default();
    ready(Ok(Greeting {
        text: format!("request {request_id}"),
    }))
}

fn ada() -> Greet {
    Greet {
        name: "ada".to_string(),
    }
}

fn item(id: &str) -> Lookup {
    Lookup { id: id.to_string() }
}

fn stderr_json(response: &Response) -> serde_json::Value {
    serde_json::from_slice(&response.stderr).expect("stderr carries the JSON envelope")
}

#[tokio::test]
async fn call_text() {
    let metadata = Metadata::default();
    let response = Command::new(&metadata, Format::Text).call(greet, ada()).await;

    assert_eq!(response.exit, 0);
    assert_eq!(response.stderr, b"");
    assert_eq!(response.stdout, b"hello, ada\n");
}

#[tokio::test]
async fn call_json() {
    let metadata = Metadata::default();
    let response = Command::new(&metadata, Format::Json).call(greet, ada()).await;

    assert_eq!(response.exit, 0);
    let stdout = String::from_utf8(response.stdout).expect("json is utf-8");
    assert!(stdout.ends_with("}\n"));
    assert!(stdout.contains("\n  \"text\""));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout).expect("decode stdout"),
        serde_json::json!({ "text": "hello, ada" })
    );
}

#[tokio::test]
async fn call_handler_error() {
    let metadata = Metadata::default();
    let command = Command::new(&metadata, Format::Json);

    let response = command.call(lookup, item("42")).await;

    assert_eq!(response.exit, 2);
    assert_eq!(response.stdout, b"");
    assert_eq!(
        stderr_json(&response),
        serde_json::json!({ "error": "not_found", "message": "no item 42", "exit-code": 2 })
    );

    let text = Command::new(&metadata, Format::Text).call(lookup, item("42")).await;
    assert_eq!(text.exit, 2);
    assert_eq!(text.stderr, b"error[not_found]: no item 42\n");
}

#[tokio::test]
async fn hints_by_error() {
    let metadata = Metadata::default();
    let command = Command::new(&metadata, Format::Text).hints(|error| {
        (error.code() == "not_found").then_some(Cow::Borrowed("run `app list` to see the items"))
    });

    let hinted = command.call(lookup, item("42")).await;
    assert_eq!(hinted.exit, 2);
    assert_eq!(
        hinted.stderr,
        b"error[not_found]: no item 42\nhint: run `app list` to see the items\n"
    );

    let unhinted = command.call(reject, ada()).await;
    assert_eq!(unhinted.exit, 1);
    assert_eq!(unhinted.stderr, b"error[bad_request]: name is required\n");
}

#[tokio::test]
async fn merged_commands() {
    let greeting = Handlers::new().command("greet", greet);
    let looking = Handlers::new().command("lookup", lookup);
    let pinging = Handlers::new().command("ping", ping);
    let router = Handlers::from([greeting, looking, pinging])
        .into_router()
        .name("app")
        .version("1.2.3")
        .about("Greets people")
        .hints(|error| (error.code() == "not_found").then_some(Cow::Borrowed("run `app list`")));

    assert_eq!(router.commands().collect::<Vec<_>>(), ["greet", "lookup", "ping"]);

    let ok = router.run(["app", "greet", "ada"]).await;
    assert_eq!(ok.exit, 0);
    assert_eq!(ok.stdout, b"hello, ada\n");

    let unit = router.run(["app", "--format", "json", "ping"]).await;
    assert_eq!(unit.exit, 0);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&unit.stdout).expect("decode json"),
        serde_json::json!({ "text": "pong" })
    );

    let missing = router.run(["app", "lookup", "42"]).await;
    assert_eq!(missing.exit, 2);
    assert_eq!(missing.stderr, b"error[not_found]: no item 42\nhint: run `app list`\n");

    let unknown = router.run(["app", "bogus"]).await;
    assert_eq!(unknown.exit, USAGE_EXIT);
    assert_eq!(unknown.stdout, b"");
    let stderr = String::from_utf8(unknown.stderr).expect("clap renders utf-8");
    assert!(stderr.contains("bogus") && stderr.contains("Usage: app"), "{stderr}");

    let conflict = router.run(["app", "-v", "-q", "ping"]).await;
    assert_eq!(conflict.exit, USAGE_EXIT);

    let version = router.run(["app", "--version"]).await;
    assert_eq!(version.exit, 0);
    assert_eq!(String::from_utf8(version.stdout).expect("utf-8").trim(), "app 1.2.3");

    let completion = router.completions(Shell::Bash);
    assert_eq!(completion.exit, 0);
    let script = String::from_utf8(completion.stdout).expect("utf-8");
    assert!(script.contains("greet"));
    assert!(script.contains("lookup"));
}

#[tokio::test]
async fn command_span() {
    let (spans, _guard) = Spans::install();
    let router = Handlers::new().command("greet", greet).into_router().name("app");
    let mut metadata = Metadata::default();
    metadata.request_id = Some("req-1".to_string());
    metadata.correlation_id = Some("corr-1".to_string());

    let response = router.run_with(["app", "greet", "ada"], &metadata).await;

    assert_eq!(response.exit, 0);
    assert_eq!(
        spans.handler(),
        fields([("request_id", "req-1"), ("correlation_id", "corr-1"), ("command", "greet")])
    );
}

#[tokio::test]
async fn request_metadata() {
    let router = Handlers::new().command("whoami", whoami).into_router().name("app");
    let mut metadata = Metadata::default();
    metadata.request_id = Some("req-1".to_string());

    let response = router.run_with(["app", "whoami"], &metadata).await;

    assert_eq!(response.exit, 0);
    assert_eq!(response.stdout, b"request req-1\n");
}

// The input type's doc comments are the help text: the struct's for the
// subcommand's `about`, each field's for its argument.
#[tokio::test]
async fn help_from_docs() {
    let router =
        Handlers::new().command("greet", greet).into_router().name("app").about("Greets people");

    let help = router.run(["app", "--help"]).await;
    assert_eq!(help.exit, 0);
    let text = String::from_utf8(help.stdout).expect("utf-8");
    assert!(text.starts_with("Greets people"), "{text}");
    assert!(text.contains("greet  Greet someone by name"), "{text}");

    let verb = router.run(["app", "greet", "-h"]).await;
    assert_eq!(verb.exit, 0);
    let text = String::from_utf8(verb.stdout).expect("utf-8");
    assert!(text.starts_with("Greet someone by name"), "{text}");
    assert!(text.contains("<NAME>  Who to greet"), "{text}");
}

// A decoder's refusal is its own error's envelope, not a clap usage error.
#[tokio::test]
async fn command_with_decoder() {
    let router = Handlers::new()
        .command_with(
            clap::Command::new("lookup").arg(clap::Arg::new("id").required(true)),
            lookup,
            |matches| {
                let id = matches.get_one::<String>("id").expect("id is required");
                if id.chars().all(|c| c.is_ascii_digit()) {
                    Ok(Lookup { id: id.clone() })
                } else {
                    Err(omnia_sdk::Error::bad_request(
                        "not-an-id",
                        format!("`{id}` is not an item id"),
                    ))
                }
            },
        )
        .into_router();

    let decoded = router.run(["app", "lookup", "42"]).await;
    assert_eq!(decoded.exit, 2);
    assert_eq!(decoded.stderr, b"error[not_found]: no item 42\n");

    let refused = router.run(["app", "--format", "json", "lookup", "forty-two"]).await;
    assert_eq!(refused.exit, 1);
    assert_eq!(
        stderr_json(&refused),
        serde_json::json!({
            "error": "not-an-id",
            "message": "`forty-two` is not an item id",
            "exit-code": 1
        })
    );
}

#[derive(Debug, thiserror::Error)]
#[error("could not look up the item")]
struct LookupError(#[source] omnia_sdk::Error);

// The `capability_errors` table in `api.rs` owns the source chain's other
// domain errors.
#[tokio::test]
async fn typed_handler_error() {
    let router = Handlers::new()
        .command("lookup", |(): ()| ready(Err::<(), _>(LookupError(not_found!("no item 42")))))
        .into_router();

    let response = router.run(["app", "--format", "json", "lookup"]).await;

    assert_eq!(response.exit, 2);
    assert_eq!(
        stderr_json(&response),
        serde_json::json!({
            "error": "not_found",
            "message": "could not look up the item: no item 42",
            "exit-code": 2
        })
    );
}

#[test]
#[should_panic(expected = "duplicate command `greet`")]
fn duplicate_command() {
    let _handlers = Handlers::new().command("greet", greet).command("greet", greet);
}

// The name is checked as given, before the input's grammar can replace it.
#[test]
#[should_panic(expected = "command name cannot be empty")]
fn empty_name() {
    struct Renamed;

    impl clap::FromArgMatches for Renamed {
        fn from_arg_matches(_matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
            Ok(Self)
        }

        fn update_from_arg_matches(
            &mut self, _matches: &clap::ArgMatches,
        ) -> Result<(), clap::Error> {
            Ok(())
        }
    }

    impl Args for Renamed {
        fn augment_args(command: clap::Command) -> clap::Command {
            command.name("renamed")
        }

        fn augment_args_for_update(command: clap::Command) -> clap::Command {
            Self::augment_args(command)
        }
    }

    let _handlers =
        Handlers::new().command("", |_input: Renamed| ready(Ok::<_, omnia_sdk::Error>(())));
}

#[cfg(feature = "http")]
mod http_parity {
    use axum::Json;
    use axum::body::{Body, to_bytes};
    use axum::extract::Query;
    use axum::routing::get;
    use http::{Request, StatusCode};
    use omnia_sdk::ErrorBody;
    use tower::ServiceExt as _;

    use super::*;

    async fn lookup_route(Query(input): Query<Lookup>) -> Result<Json<Greeting>, omnia_sdk::Error> {
        lookup(input).await.map(Json)
    }

    // One `Handlers` carries the path and the subcommand, and the one router
    // answers both with the same error body.
    #[tokio::test]
    async fn handler_error() {
        let router = Handlers::new()
            .route("/items", get(lookup_route))
            .command("lookup", lookup)
            .into_router();

        let response = router.run(["app", "--format", "json", "lookup", "42"]).await;
        let command_body: ErrorBody =
            serde_json::from_slice(&response.stderr).expect("stderr carries an error body");

        let request =
            Request::builder().uri("/items?id=42").body(Body::empty()).expect("build request");
        let http =
            axum::Router::from(router).oneshot(request).await.expect("router serves request");
        assert_eq!(http.status(), StatusCode::NOT_FOUND);
        let bytes = to_bytes(http.into_body(), usize::MAX).await.expect("collect body");
        let http_body: ErrorBody =
            serde_json::from_slice(&bytes).expect("http carries an error body");

        assert_eq!(command_body, http_body);
        assert_eq!(command_body.error, "not_found");
        assert_eq!(response.exit, 2);
    }

    #[tokio::test]
    async fn handler_error_detail() {
        async fn detailed_lookup(input: Lookup) -> Result<Greeting, omnia_sdk::Error> {
            let detail = json!({ "id": input.id });
            lookup(input).await.map_err(|error| error.with_detail(detail))
        }

        let router = Handlers::new()
            .route(
                "/items",
                get(async |Query(input): Query<Lookup>| detailed_lookup(input).await.map(Json)),
            )
            .command("lookup", detailed_lookup)
            .into_router();

        let response = router.run(["app", "--format", "json", "lookup", "42"]).await;
        let mut command_body = stderr_json(&response);
        command_body.as_object_mut().expect("envelope is an object").remove("exit-code");

        let request =
            Request::builder().uri("/items?id=42").body(Body::empty()).expect("build request");
        let http =
            axum::Router::from(router).oneshot(request).await.expect("router serves request");
        let bytes = to_bytes(http.into_body(), usize::MAX).await.expect("collect body");
        let http_body: serde_json::Value =
            serde_json::from_slice(&bytes).expect("http carries an error body");

        assert_eq!(command_body, http_body);
        assert_eq!(http_body["detail"], json!({ "id": "42" }));
    }
}
