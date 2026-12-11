//! The [`Endpoint`] seam a backend implements, and the [`Event`] that crosses
//! it.

use std::fmt::Debug;
use std::pin::Pin;
use std::sync::Arc;

use futures::{FutureExt as _, Stream, future};
use omnia_core::FutureResult;

use crate::Error;

/// Stream of events.
pub type Events = Pin<Box<dyn Stream<Item = Event> + Send>>;

/// Stateful handle to a WebSocket endpoint.
///
/// A backend implements [`events`](Self::events) and [`send`](Self::send),
/// and overrides the optional operations it serves.
pub trait Endpoint: Debug + Send + Sync + 'static {
    /// Subscribe to incoming events from WebSocket clients.
    ///
    /// After processing each event, acknowledge it with [`Self::handled`].
    /// Dropping the stream ends the subscription.
    fn events(&self) -> FutureResult<Events>;

    /// Acknowledge one incoming event after handling finishes.
    ///
    /// The trigger calls this once for each event it takes, however its
    /// handling ends. Direct readers of [`Self::events`] must do the same
    /// unless they hand the event to [`crate::WebSocketHandler::handle`].
    /// The handler passes the event without its payload.
    ///
    /// The default releases an event that [`WebSocketDefault`](crate::WebSocketDefault)
    /// raised, so a backend that wraps it need not override this. It does
    /// nothing for any other event. A wrapper that filters an event out must
    /// acknowledge it. To transform an event, modify it in place or clone it
    /// so that the acknowledgement still belongs to the original delivery.
    fn handled(&self, event: &Event) {
        event.release();
    }

    /// Send an event to each open connection named in `sockets`, or to every
    /// open connection when `None`.
    ///
    /// A named connection that is not open is skipped.
    fn send(&self, event: Event, sockets: Option<Vec<String>>) -> FutureResult<()>;

    /// Send an event to every open connection except those named in `except`.
    ///
    /// An id in `except` that is not open is skipped. A backend that does not
    /// override it sends an empty `except` through [`send`](Self::send), and
    /// fails with [`Error::Unsupported`] for any other.
    fn broadcast(&self, event: Event, except: Vec<String>) -> FutureResult<()> {
        if except.is_empty() {
            return self.send(event, None);
        }
        unsupported("exclude connections from a broadcast")
    }

    /// Close the connection `connection`, sending `frame` to its peer.
    ///
    /// `None` sends a close frame with no status code. Closing a connection
    /// that is not open succeeds.
    fn close(&self, connection: String, frame: Option<CloseFrame>) -> FutureResult<()> {
        let _ = (connection, frame);
        unsupported("close a connection")
    }

    /// Whether the connection `connection` is open.
    fn exists(&self, connection: String) -> FutureResult<bool> {
        let _ = connection;
        unsupported("tell whether a connection is open")
    }
}

fn unsupported<T: Send + 'static>(what: &str) -> FutureResult<T> {
    let error = Error::Unsupported(format!("this backend cannot {what}"));
    future::ready(Err(error.into())).boxed()
}

// the host's side of a guest's `client` handle
pub type ClientProxy = Arc<dyn Endpoint>;

/// A WebSocket event crossing the boundary.
///
/// The host owns event state; backends translate to and from their wire
/// representation at the [`Endpoint`] seam. Non-exhaustive so a new field is
/// not a breaking change: construct via [`Event::new`] and set fields
/// directly.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Event {
    /// The id of the connection the event came from.
    ///
    /// The backend mints it, and never gives a closed connection's id to
    /// another. The host refuses an event without one.
    pub socket_addr: Option<String>,
    /// The event data.
    pub data: Vec<u8>,
    /// The frame type `data` travels in.
    pub frame: Frame,
    /// The route key used to select a guest, when the event carries one.
    ///
    /// An event without a route reaches only a catch-all guest.
    pub route: Option<String>,
    // specific to one delivery to one reader, even if the event is cloned
    pub(crate) handled: Option<Arc<tokio::sync::Notify>>,
}

impl Event {
    /// Create a binary event with the given payload.
    #[must_use]
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            ..Self::default()
        }
    }

    // the event without its payload, to acknowledge once the payload has moved
    pub(crate) fn header(&self) -> Self {
        Self {
            socket_addr: self.socket_addr.clone(),
            data: Vec::new(),
            frame: self.frame,
            route: self.route.clone(),
            handled: self.handled.clone(),
        }
    }

    // lets the built-in server read this delivery's connection again
    pub(crate) fn release(&self) {
        if let Some(handled) = &self.handled {
            handled.notify_one();
        }
    }
}

/// The frame type an [`Event`]'s data travels in, as RFC 6455 defines it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Frame {
    /// Bytes, opaque to the host.
    #[default]
    Binary,
    /// Text, whose data is UTF-8.
    Text,
}

/// The status a close frame carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseFrame {
    /// The status code, as RFC 6455 section 7.4 defines it.
    pub code: u16,
    /// Why the connection closed, at most 123 bytes of UTF-8.
    pub reason: String,
}
