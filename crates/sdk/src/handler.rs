//! The transport-neutral handlers a guest registers, and the router that
//! serves them over HTTP, messaging, WebSocket, and the command line.

use std::error::Error;
use std::future::Future;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde::de::DeserializeOwned;

#[cfg(feature = "command")]
use crate::command::program::{Commands, Program};
use crate::messaging::{Delivery, Message, Topics};
use crate::websocket::{Event, Events};

/// Transport-neutral invocation metadata.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Metadata {
    /// Identifies this invocation at its transport boundary.
    pub request_id: Option<String>,

    /// Correlates work across transport and capability boundaries.
    pub correlation_id: Option<String>,

    /// Identifies the invocation that directly caused this work.
    pub causation_id: Option<String>,

    /// The tenant the work is done for, when the transport names one.
    pub tenant: Option<String>,

    /// The latest instant at which the caller considers the work useful.
    ///
    /// The Omnia host sets it on every HTTP request and messaging delivery, to
    /// the instant its guest timeout expires. A command runs unbounded and
    /// carries none.
    pub deadline: Option<SystemTime>,
}

impl Metadata {
    /// Build metadata from a transport's named-value lookup.
    ///
    /// Names are the transport-neutral `request-id` / `correlation-id` /
    /// `causation-id` / `tenant` / `deadline`. A missing request id is minted
    /// so every invocation is observable; the correlation id falls back to the
    /// request id. The `deadline` is decimal milliseconds since the Unix epoch,
    /// and a value that does not parse reads as none.
    ///
    /// # Panics
    ///
    /// Panics if the platform's random source fails while minting a request id.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let request_id = lookup("request-id").unwrap_or_else(request_id);

        Self {
            correlation_id: Some(lookup("correlation-id").unwrap_or_else(|| request_id.clone())),
            request_id: Some(request_id),
            causation_id: lookup("causation-id"),
            tenant: lookup("tenant"),
            deadline: lookup("deadline").and_then(|millis| {
                SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(millis.parse().ok()?))
            }),
        }
    }

    // a transport's metadata pairs, matched by name without case, with the
    // deadline the transport carries beside them
    pub(crate) fn from_pairs(pairs: &[(String, String)], deadline: Option<SystemTime>) -> Self {
        Self {
            deadline,
            ..Self::from_lookup(|name| {
                pairs
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.clone())
            })
        }
    }
}

// A fresh request id: 32 lowercase hex chars from 128 bits of the platform's
// CSPRNG, which is `wasi:random` in a guest and the OS on native.
fn request_id() -> String {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("the platform's random source is available");
    format!("{:032x}", u128::from_be_bytes(bytes))
}

/// Context owned by one handler call.
///
/// With the `http` feature it is also an axum extractor, so an HTTP handler
/// is `async fn(Context, ..)`.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// Transport-neutral invocation metadata.
    pub metadata: Metadata,
}

impl Context {
    /// A context carrying `metadata`, typically to unit-test a handler.
    #[must_use]
    pub const fn new(metadata: Metadata) -> Self {
        Self { metadata }
    }
}

/// An application handler: an `async fn(Context, I)` or an `async fn(I)`
/// that returns `Result<O, E>`.
///
/// A handler that reads its invocation's [`Metadata`] takes the [`Context`]
/// first, as an HTTP handler takes it as its leading extractor, and one that
/// does not leaves it out. `M` is the fn's argument list as a tuple,
/// `(Context, I)` or `(I,)`, so it is inferred and never named.
///
/// Every such fn, and every `Clone` closure of either shape, is a `Handler`
/// through the blanket impls. Implement the trait by hand only for a non-fn
/// type.
pub trait Handler<I, M>: Clone + Send + Sync + 'static {
    /// The typed handler output.
    type Output: Send;

    /// The handler failure.
    ///
    /// A topic or subcommand reports it as an [`Error`](crate::Error):
    ///
    /// - The first domain error in its source chain sets the kind and code. That is an [`Error`](crate::Error), a host's
    ///   [`types::Error`](crate::keyvalue::types::Error), or a typed outcome
    ///   the [`Error`](crate::Error) docs list.
    /// - Any other error is a [`ServerError`](crate::ErrorKind::ServerError) with
    ///   the code `server_error`.
    /// - The description is the whole chain.
    type Error: Error + Send + Sync + 'static;

    /// Execute the handler.
    ///
    /// # Errors
    ///
    /// Returns the handler's error.
    fn call(
        self, context: Context, input: I,
    ) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send;
}

// `I` is a trait parameter rather than an associated type: an associated
// `Input` would be unconstrained in these blanket impls (E0207). `M` keeps
// them apart, as a fn has one argument list or the other.
impl<F, Fut, I, O, E> Handler<I, (Context, I)> for F
where
    F: FnOnce(Context, I) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<O, E>> + Send,
    O: Send,
    E: Error + Send + Sync + 'static,
{
    type Error = E;
    type Output = O;

    fn call(
        self, context: Context, input: I,
    ) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send {
        self(context, input)
    }
}

impl<F, Fut, I, O, E> Handler<I, (I,)> for F
where
    F: FnOnce(I) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<O, E>> + Send,
    O: Send,
    E: Error + Send + Sync + 'static,
{
    type Error = E;
    type Output = O;

    fn call(
        self, _context: Context, input: I,
    ) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send {
        self(input)
    }
}

/// HTTP routes, messaging topics, a WebSocket handler, and subcommands
/// awaiting their [`Router`].
///
/// A module registers its paths, topics, and subcommands on one of these and
/// the guest merges them (`Handlers::from([..])` or [`merge`](Self::merge)),
/// closing the whole with [`into_router`](Self::into_router). Two handlers
/// for one path and method, one topic, one subcommand, or WebSocket events
/// are refused when they meet.
///
/// # Examples
///
/// ```rust
/// use std::convert::Infallible;
///
/// use omnia_sdk::{Context, Handlers, Router};
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct Greet {
///     name: String,
/// }
///
/// async fn greet(context: Context, input: Greet) -> Result<String, Infallible> {
///     Ok(format!("hello, {} ({:?})", input.name, context.metadata.request_id))
/// }
///
/// fn router() -> Router {
///     Handlers::new().topic("greet", greet).into_router()
/// }
/// ```
#[derive(Clone, Debug, Default)]
#[must_use = "handlers serve nothing until closed with `into_router`"]
pub struct Handlers {
    #[cfg(feature = "http")]
    pub(crate) http: axum::Router,
    topics: Topics,
    websocket: Events,
    #[cfg(feature = "command")]
    pub(crate) commands: Commands,
}

impl Handlers {
    /// Create an empty set of handlers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one handler for one exact topic, decoding the payload as JSON.
    ///
    /// # Panics
    ///
    /// Panics when the topic is empty or already registered.
    pub fn topic<F, I, M>(self, topic: impl Into<String>, handler: F) -> Self
    where
        F: Handler<I, M>,
        I: DeserializeOwned + Send + 'static,
        M: 'static,
    {
        self.topic_with(topic, handler, crate::messaging::json)
    }

    /// Register one handler for one exact topic with a decoder over the whole delivery.
    ///
    /// A decoder's refusal fails the delivery as a
    /// [`BadRequest`](crate::ErrorKind::BadRequest) with the code `undecodable`,
    /// whatever its own kind and code, and keeps its description.
    ///
    /// # Panics
    ///
    /// Panics when the topic is empty or already registered.
    pub fn topic_with<F, I, M, D>(mut self, topic: impl Into<String>, handler: F, decode: D) -> Self
    where
        F: Handler<I, M>,
        I: Send + 'static,
        M: 'static,
        D: Fn(&Delivery) -> crate::Result<I> + Send + Sync + 'static,
    {
        self.topics = self.topics.register(topic, handler, decode, |_output| Ok(None));
        self
    }

    /// Register one handler for one exact topic that answers each request with its output.
    ///
    /// The payload decodes as JSON, and the output is the reply's JSON
    /// [`Message`]. The guest's messaging export sends the reply to the
    /// delivery's [`reply_to`](Delivery::reply_to) through the
    /// [`DEFAULT`](crate::messaging::DEFAULT) broker, and drops it when the
    /// delivery awaits no reply.
    ///
    /// # Panics
    ///
    /// Panics when the topic is empty or already registered.
    pub fn request<F, I, M>(mut self, topic: impl Into<String>, handler: F) -> Self
    where
        F: Handler<I, M>,
        F::Output: Serialize,
        I: DeserializeOwned + Send + 'static,
        M: 'static,
    {
        let reply = |output| Message::json(&output).map(Some);
        self.topics = self.topics.register(topic, handler, crate::messaging::json, reply);
        self
    }

    /// Register one handler for one exact topic that answers each request with the [`Message`] it returns.
    ///
    /// The decoder reads the whole delivery, as on
    /// [`topic_with`](Self::topic_with), and the reply goes where
    /// [`request`](Self::request) sends one.
    ///
    /// # Panics
    ///
    /// Panics when the topic is empty or already registered.
    pub fn request_with<F, I, M, D>(
        mut self, topic: impl Into<String>, handler: F, decode: D,
    ) -> Self
    where
        F: Handler<I, M, Output = Message>,
        I: Send + 'static,
        M: 'static,
        D: Fn(&Delivery) -> crate::Result<I> + Send + Sync + 'static,
    {
        self.topics = self.topics.register(topic, handler, decode, |reply| Ok(Some(reply)));
        self
    }

    /// Register the handler for every WebSocket event the deployment routes to the guest.
    ///
    /// The handler takes the whole [`Event`], as `async fn(Event)` or
    /// `async fn(Context, Event)`, and reads the event's route and connection
    /// there. Its output is dropped: it answers a peer by sending through a
    /// [`Client`](crate::websocket::Client). The [`Context`] reads its
    /// metadata from the event's.
    ///
    /// # Panics
    ///
    /// Panics when a WebSocket handler is already registered.
    pub fn websocket<F, M>(mut self, handler: F) -> Self
    where
        F: Handler<Event, M>,
        M: 'static,
    {
        self.websocket = self.websocket.register(handler);
        self
    }

    /// Take every route, topic, subcommand, and WebSocket handler of `other`.
    ///
    /// # Panics
    ///
    /// Panics when a path of `other` overlaps an existing route for the same
    /// method, or a topic, subcommand, or WebSocket handler of `other` is
    /// already registered.
    pub fn merge(self, other: Self) -> Self {
        Self {
            #[cfg(feature = "http")]
            http: self.http.merge(other.http),
            topics: self.topics.merge(other.topics),
            websocket: self.websocket.merge(other.websocket),
            #[cfg(feature = "command")]
            commands: self.commands.merge(other.commands),
        }
    }

    /// Close the handlers into the [`Router`] that serves HTTP requests,
    /// dispatches messaging deliveries and WebSocket events, and runs argv.
    pub fn into_router(self) -> Router {
        Router {
            #[cfg(feature = "http")]
            http: self.http,
            topics: self.topics,
            websocket: self.websocket,
            #[cfg(feature = "command")]
            program: Program::new(self.commands),
        }
    }
}

impl<const N: usize> From<[Self; N]> for Handlers {
    fn from(parts: [Self; N]) -> Self {
        parts.into_iter().reduce(Self::merge).unwrap_or_default()
    }
}

// links to `command`-only methods take an anchor, which resolves without the feature
/// A finished router, ready to serve HTTP requests, dispatch messaging
/// deliveries and WebSocket events, and run argv.
///
/// [`Handlers::into_router`] is the one way to build it: every route, topic,
/// subcommand, and the WebSocket handler is registered on a [`Handlers`]
/// first. With the `command`
/// feature the router is also the program clap shows around its subcommands:
/// [`name`](Self#method.name), [`version`](Self#method.version),
/// [`about`](Self#method.about), and [`env_prefix`](Self#method.env_prefix)
/// set what `--help`, `--version`, and [`Metadata::from_env`] read, and
/// [`hints`](Self#method.hints) the remedy every failure may carry.
#[derive(Clone, Debug)]
#[must_use = "a router serves nothing until it handles a request or delivery or runs argv"]
pub struct Router {
    #[cfg(feature = "http")]
    pub(crate) http: axum::Router,
    topics: Topics,
    pub(crate) websocket: Events,
    #[cfg(feature = "command")]
    pub(crate) program: Program,
}

impl Router {
    /// The exact topics registered on this router, in order.
    pub fn topics(&self) -> impl Iterator<Item = &str> {
        self.topics.topics()
    }

    /// Dispatch one delivery by exact topic, returning a request route's reply.
    ///
    /// A [`topic`](Handlers::topic) route returns `None`, and a
    /// [`request`](Handlers::request) route the [`Message`] that answers the
    /// delivery.
    ///
    /// A broker serving the router acts on a failure by its code and kind:
    ///
    /// - It drops one with the code `undecodable`, which no redelivery decodes.
    /// - It redelivers a [`BadGateway`](crate::ErrorKind::BadGateway), which may
    ///   succeed later.
    ///
    /// # Errors
    ///
    /// - A [`BadRequest`](crate::ErrorKind::BadRequest) with the code
    ///   `missing-topic` when the delivery has no topic.
    /// - A [`NotFound`](crate::ErrorKind::NotFound) with the code `unhandled-topic`
    ///   when no route takes the topic.
    /// - A [`BadRequest`](crate::ErrorKind::BadRequest) with the code
    ///   `undecodable` when the payload does not decode.
    /// - The handler's error when it fails, as [`Handler::Error`] describes.
    /// - A [`ServerError`](crate::ErrorKind::ServerError) with the code
    ///   `invalid` when a request route's output does not encode as JSON.
    pub async fn handle(&self, delivery: Delivery) -> crate::Result<Option<Message>> {
        self.topics.handle(delivery).await
    }
}
