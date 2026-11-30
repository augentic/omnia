//! The limits the HTTP trigger holds each connection to.

use std::collections::HashMap;
use std::fmt::Debug;
use std::future::{Future, pending};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Frame, SizeHint};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use super::ServerOptions;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Limit {
    Header,
    Idle,
    Send,
}

impl Limit {
    fn log(self) {
        match self {
            Self::Header => tracing::debug!(
                "closing a connection that sent no request head within HTTP_HEADER_TIMEOUT_MS"
            ),
            Self::Idle => {
                tracing::debug!("closing a connection idle for HTTP_IDLE_TIMEOUT_MS");
            }
            Self::Send => tracing::warn!(
                "closing a connection whose response waited HTTP_SEND_TIMEOUT_MS on a client that stopped reading"
            ),
        }
    }
}

pub(super) struct Connection {
    state: Mutex<State>,
    header: Duration,
    idle: Duration,
    send: Duration,
    // wakes the driver when the connection's next deadline moves earlier
    changed: Notify,
}

struct State {
    started: Instant,
    served: bool,
    in_flight: usize,
    quiet_since: Instant,
    next: u64,
    // when hyper took each response's last frame without asking for the next
    waits: HashMap<u64, Instant>,
}

impl Connection {
    pub(super) fn new(options: &ServerOptions) -> Arc<Self> {
        let now = Instant::now();
        Arc::new(Self {
            state: Mutex::new(State {
                started: now,
                served: false,
                in_flight: 0,
                quiet_since: now,
                next: 0,
                waits: HashMap::new(),
            }),
            header: options.header_timeout,
            idle: options.idle_timeout,
            send: options.send_timeout,
            changed: Notify::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("connection lock")
    }

    fn deadline(&self) -> Option<(Instant, Limit)> {
        let state = self.state();
        let quiet = if !state.served {
            Some((state.started + self.header, Limit::Header))
        } else if state.in_flight == 0 {
            Some((state.quiet_since + self.idle, Limit::Idle))
        } else {
            None
        };
        let send = state.waits.values().min().map(|since| (*since + self.send, Limit::Send));
        drop(state);
        quiet.into_iter().chain(send).min()
    }

    pub(super) fn begin(self: &Arc<Self>) -> Request {
        let mut state = self.state();
        state.served = true;
        state.in_flight += 1;
        let id = state.next;
        state.next += 1;
        drop(state);
        Request {
            connection: Arc::clone(self),
            id,
            waiting: false,
        }
    }

    fn end(&self, id: u64) {
        let mut state = self.state();
        state.waits.remove(&id);
        state.in_flight -= 1;
        if state.in_flight == 0 {
            state.quiet_since = Instant::now();
            drop(state);
            self.changed.notify_one();
        }
    }

    // the limits keep running once `stopped` resolves, so a drain waits at
    // most for them
    pub(super) async fn drive<F, E, G>(
        &self, conn: F, stopped: impl Future<Output = ()>, graceful: G,
    ) where
        F: Future<Output = Result<(), E>>,
        E: Debug,
        G: FnOnce(Pin<&mut F>),
    {
        let mut conn = pin!(conn);
        let mut stopped = pin!(stopped);
        let mut graceful = Some(graceful);

        loop {
            let changed = self.changed.notified();
            let deadline = self.deadline();
            if let Some((at, limit)) = deadline
                && at <= Instant::now()
            {
                limit.log();
                return;
            }

            let due = async {
                match deadline {
                    Some((at, _)) => sleep_until(at).await,
                    None => pending().await,
                }
            };
            tokio::select! {
                biased;
                () = &mut stopped, if graceful.is_some() => {
                    if let Some(graceful) = graceful.take() {
                        graceful(conn.as_mut());
                    }
                }
                () = changed => {}
                () = due => {}
                result = conn.as_mut() => {
                    if let Err(error) = result {
                        tracing::debug!("connection error: {error:?}");
                    }
                    return;
                }
            }
        }
    }
}

// in flight until its response's body is dropped
pub(super) struct Request {
    connection: Arc<Connection>,
    id: u64,
    waiting: bool,
}

impl Request {
    pub(super) const fn track<B>(self, body: B) -> Tracked<B> {
        Tracked { body, request: self }
    }

    // only a connection's first wait can move its deadline earlier
    fn took(&mut self) {
        self.waiting = true;
        let mut state = self.connection.state();
        let first = state.waits.is_empty();
        state.waits.insert(self.id, Instant::now());
        drop(state);
        if first {
            self.connection.changed.notify_one();
        }
    }

    fn asked(&mut self) {
        if std::mem::take(&mut self.waiting) {
            self.connection.state().waits.remove(&self.id);
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.connection.end(self.id);
    }
}

pub(super) struct Tracked<B> {
    body: B,
    request: Request,
}

impl<B> Body for Tracked<B>
where
    B: Body + Unpin,
{
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>, cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        this.request.asked();
        let polled = Pin::new(&mut this.body).poll_frame(cx);
        if let Poll::Ready(Some(Ok(_))) = polled {
            this.request.took();
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
