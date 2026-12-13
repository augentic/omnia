//! The WebSocket handler a router dispatches each event to.

mod support;

use std::future::{Ready, ready};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use omnia_sdk::websocket::types::Error as Wire;
use omnia_sdk::websocket::{self, Event, Message};
use omnia_sdk::{Context, Handlers};

use self::support::{Spans, fields};

const DEADLINE_MS: u64 = 1_700_000_000_000;

fn event(text: &str) -> Event {
    Event {
        connection: "conn-1".to_owned(),
        route: Some("chat.lobby".to_owned()),
        message: Message::Text(text.to_owned()),
        metadata: vec![("request-id".to_owned(), "req-1".to_owned())],
        deadline: Some(DEADLINE_MS),
    }
}

fn ignore(_: Event) -> Ready<Result<(), omnia_sdk::Error>> {
    ready(Ok(()))
}

// the host's class of a wire error, by name, and its message
fn class(error: &Wire) -> (&'static str, &str) {
    match error {
        Wire::NotFound(message) => ("not-found", message),
        Wire::Denied(message) => ("denied", message),
        Wire::Invalid(message) => ("invalid", message),
        Wire::Unsupported(message) => ("unsupported", message),
        Wire::Unavailable(message) => ("unavailable", message),
        Wire::Other(message) => ("other", message),
    }
}

// The handler takes the whole event, and its context reads the event's
// metadata and deadline.
#[tokio::test]
async fn routed_event() {
    let (spans, _guard) = Spans::install();
    let seen = Arc::new(Mutex::new(None));
    let record = {
        let seen = Arc::clone(&seen);
        move |context: Context, event: Event| {
            *seen.lock().expect("record") = Some((context.metadata, event));
            ready(Ok::<(), omnia_sdk::Error>(()))
        }
    };
    let router = Handlers::new().websocket(record).into_router();

    websocket::handle(&router, event("hello")).await.expect("handled");

    let (metadata, event) = seen.lock().expect("recorded").take().expect("the handler ran");
    assert_eq!(metadata.request_id.as_deref(), Some("req-1"));
    assert_eq!(metadata.deadline, UNIX_EPOCH.checked_add(Duration::from_millis(DEADLINE_MS)));
    assert_eq!(event.connection, "conn-1");
    assert!(matches!(&event.message, Message::Text(text) if text == "hello"));
    assert_eq!(
        spans.handler(),
        fields([
            ("request_id", "req-1"),
            ("correlation_id", "req-1"),
            ("route", "chat.lobby"),
            ("connection", "conn-1"),
        ])
    );
}

#[tokio::test]
async fn no_handler() {
    let router = Handlers::new().into_router();

    let error = websocket::handle(&router, event("hello")).await.expect_err("no handler");

    assert_eq!(class(&error), ("not-found", "the router has no websocket handler"));
}

// The host logs a handler's error under its own class: a host failure keeps
// the class it came back with, and any other error takes its kind's.
#[tokio::test]
async fn failing_handler() {
    let fail = |event: Event| {
        let Message::Text(case) = event.message else {
            unreachable!("every case is text");
        };
        ready(Err::<(), _>(match case.as_str() {
            "denied" => omnia_sdk::Error::from(Wire::Denied("no key".into())),
            "invalid" => omnia_sdk::Error::from(Wire::Invalid("no messages".into())),
            "unsupported" => omnia_sdk::Error::from(Wire::Unsupported("no binary".into())),
            "unavailable" => omnia_sdk::Error::from(Wire::Unavailable("store down".into())),
            "bad-request" => omnia_sdk::Error::bad_request("bad_request", "no name"),
            "conflict" => omnia_sdk::Error::conflict("conflict", "name taken"),
            "not-found" => omnia_sdk::Error::not_found("not_found", "no room"),
            _ => omnia_sdk::Error::server_error("server_error", "broken"),
        }))
    };
    let router = Handlers::new().websocket(fail).into_router();

    for (case, expected) in [
        ("denied", ("denied", "no key")),
        ("invalid", ("invalid", "no messages")),
        ("unsupported", ("unsupported", "no binary")),
        ("unavailable", ("unavailable", "store down")),
        ("bad-request", ("invalid", "no name")),
        ("conflict", ("invalid", "name taken")),
        ("not-found", ("not-found", "no room")),
        ("server", ("other", "broken")),
    ] {
        let error = websocket::handle(&router, event(case)).await.expect_err(case);
        assert_eq!(class(&error), expected, "{case}");
    }
}

#[test]
#[should_panic(expected = "duplicate websocket handler")]
fn duplicate_handler() {
    let _handlers = Handlers::new().websocket(ignore).merge(Handlers::new().websocket(ignore));
}
