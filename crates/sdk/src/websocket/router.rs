//! The handler a [`Router`](crate::Router) dispatches each WebSocket event to.

use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use tracing::Instrument as _;

use crate::websocket::types::{self, Event};
use crate::{Context, ErrorKind, Handler, Metadata};

#[doc(hidden)]
#[macro_export]
macro_rules! __export_websocket {
    ($router:path $(,)?) => {
        #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
        const _: () = {
            struct WebSocketGuest;

            $crate::exports::websocket::export!(WebSocketGuest);

            impl $crate::exports::websocket::incoming_handler::Guest for WebSocketGuest {
                async fn handle(
                    event: $crate::websocket::types::Event,
                ) -> ::core::result::Result<(), $crate::websocket::types::Error> {
                    $crate::websocket::handle(&$router(), event).await
                }
            }
        };

        // naming the fn keeps a private one from reading as dead code
        #[cfg(not(all(target_arch = "wasm32", target_os = "wasi")))]
        const _: () = {
            let _ = $router;
        };
    };
}

/// Dispatch one `omnia:websocket` event through `router`.
///
/// The event runs inside the guest telemetry scope and reaches the handler
/// [`Handlers::websocket`](crate::Handlers::websocket) registered.
/// [`export!`](crate::websocket::export!) expands to this call, and a
/// hand-written `omnia:websocket` export calls it directly.
///
/// # Errors
///
/// Returns the failure the host logs, which leaves the connection open:
///
/// - `not-found` when the router has no WebSocket handler.
/// - The handler's error, as [`Handler::Error`] describes, under the host's
///   class of the same name: `not-found`, `denied`, `invalid`, `unsupported`,
///   or `unavailable`. Otherwise a [`NotFound`](crate::ErrorKind::NotFound) is
///   `not-found`, a [`BadRequest`](crate::ErrorKind::BadRequest) or
///   [`Conflict`](crate::ErrorKind::Conflict) is `invalid`, a
///   [`BadGateway`](crate::ErrorKind::BadGateway) is `unavailable`, and any
///   other error is `other`.
#[crate::otel::instrument(name = "websocket_guest_handle")]
pub async fn handle(router: &crate::Router, event: Event) -> Result<(), types::Error> {
    router.websocket.dispatch(event).await.map_err(|error| host_error(&error))
}

// the host's error class for a handler's error, which the host logs
fn host_error(error: &crate::Error) -> types::Error {
    let message = error.description().to_owned();
    match (error.code(), error.kind()) {
        ("not-found", _) | (_, ErrorKind::NotFound) => types::Error::NotFound(message),
        ("denied", _) => types::Error::Denied(message),
        ("invalid", _) | (_, ErrorKind::BadRequest | ErrorKind::Conflict) => {
            types::Error::Invalid(message)
        }
        ("unsupported", _) => types::Error::Unsupported(message),
        ("unavailable", _) | (_, ErrorKind::BadGateway) => types::Error::Unavailable(message),
        _ => types::Error::Other(message),
    }
}

#[derive(Clone, Default)]
pub struct Events {
    handler: Option<Arc<dyn ErasedHandler>>,
}

impl Events {
    pub fn register<F, M>(self, handler: F) -> Self
    where
        F: Handler<Event, M>,
        M: 'static,
    {
        let handler = Arc::new(Route {
            handler,
            marker: PhantomData,
        });
        self.merge(Self {
            handler: Some(handler),
        })
    }

    pub fn merge(self, other: Self) -> Self {
        assert!(self.handler.is_none() || other.handler.is_none(), "duplicate websocket handler");
        Self {
            handler: self.handler.or(other.handler),
        }
    }

    async fn dispatch(&self, event: Event) -> crate::Result<()> {
        let handler = self.handler.as_ref().ok_or_else(|| {
            crate::Error::not_found("unhandled-event", "the router has no websocket handler")
        })?;
        handler.dispatch(event).await
    }
}

impl fmt::Debug for Events {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Events").field("handler", &self.handler.is_some()).finish()
    }
}

type DispatchFuture = Pin<Box<dyn Future<Output = crate::Result<()>> + Send>>;

trait ErasedHandler: Send + Sync {
    fn dispatch(&self, event: Event) -> DispatchFuture;
}

struct Route<F, M> {
    handler: F,
    marker: PhantomData<fn() -> M>,
}

impl<F, M> ErasedHandler for Route<F, M>
where
    F: Handler<Event, M>,
    M: 'static,
{
    fn dispatch(&self, event: Event) -> DispatchFuture {
        let metadata = Metadata {
            deadline: event
                .deadline
                .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis))),
            ..Metadata::from_lookup(|name| {
                event
                    .metadata
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.clone())
            })
        };
        let span = tracing::info_span!(
            "handler",
            request_id = metadata.request_id.as_deref(),
            correlation_id = metadata.correlation_id.as_deref(),
            route = event.route.as_deref(),
            connection = event.connection.as_str(),
        );
        let handler = self.handler.clone();
        Box::pin(
            async move {
                handler
                    .call(Context::new(metadata), event)
                    .await
                    .map(drop)
                    .map_err(|error| crate::Error::from_chain(&error))
            }
            .instrument(span),
        )
    }
}
