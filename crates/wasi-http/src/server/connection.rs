//! The limits the HTTP trigger holds each connection to, and the cap on how
//! many it holds.

use std::collections::HashMap;
use std::fmt::Debug;
use std::future::{Future, pending};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Frame, SizeHint};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until};

use super::ServerOptions;

pub(super) struct Connections {
    permits: Arc<Semaphore>,
    open: Mutex<Open>,
    limits: Limits,
    // wakes an admission waiting at the cap when a connection goes quiet or
    // declines to close
    quieted: Arc<Notify>,
}

#[derive(Default)]
struct Open {
    next: u64,
    by_id: HashMap<u64, Arc<Connection>>,
}

impl Connections {
    pub(super) fn new(cap: usize, options: &ServerOptions) -> Arc<Self> {
        Arc::new(Self {
            permits: Arc::new(Semaphore::new(cap.min(Semaphore::MAX_PERMITS))),
            open: Mutex::default(),
            limits: Limits {
                header: options.header_timeout,
                idle: options.idle_timeout,
                send: options.send_timeout,
            },
            quieted: Arc::new(Notify::new()),
        })
    }

    // waits while every connection is serving a request; the admitted
    // connection's header limit starts once this returns
    pub(super) async fn admit(self: &Arc<Self>) -> Admitted {
        let permit = loop {
            let quieted = self.quieted.notified();
            if let Ok(permit) = Arc::clone(&self.permits).try_acquire_owned() {
                break permit;
            }
            self.evict_quietest();
            tokio::select! {
                permit = Arc::clone(&self.permits).acquire_owned() => {
                    break permit.expect("the connection semaphore is never closed");
                }
                () = quieted => {}
            }
        };

        let connection = Arc::new(Connection::new(self.limits, Arc::clone(&self.quieted)));
        let mut open = self.open.lock().expect("connections lock");
        let id = open.next;
        open.next += 1;
        open.by_id.insert(id, Arc::clone(&connection));
        Admitted {
            connections: Arc::clone(self),
            id,
            connection,
            _permit: permit,
        }
    }

    // one eviction at a time, so a connection still closing is not joined by
    // another
    fn evict_quietest(&self) {
        let mut quiet = Vec::new();
        for connection in self.open.lock().expect("connections lock").by_id.values() {
            let state = connection.state();
            if state.evicted {
                return;
            }
            if state.in_flight == 0 {
                quiet.push((state.quiet_since, Arc::clone(connection)));
            }
        }
        quiet.sort_by_key(|(since, _)| *since);
        for (_, connection) in quiet {
            if connection.evict() {
                break;
            }
        }
    }
}

pub(super) struct Admitted {
    connections: Arc<Connections>,
    id: u64,
    connection: Arc<Connection>,
    _permit: OwnedSemaphorePermit,
}

impl Admitted {
    pub(super) const fn connection(&self) -> &Arc<Connection> {
        &self.connection
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        self.connections.open.lock().expect("connections lock").by_id.remove(&self.id);
    }
}

#[derive(Clone, Copy)]
struct Limits {
    header: Duration,
    idle: Duration,
    send: Duration,
}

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
    limits: Limits,
    // wakes the driver when the connection's next deadline moves earlier or
    // it is asked to close
    changed: Notify,
    quieted: Arc<Notify>,
}

struct State {
    started: Instant,
    served: bool,
    in_flight: usize,
    quiet_since: Instant,
    next: u64,
    // when hyper took each response's last frame without asking for the next
    waits: HashMap<u64, Instant>,
    evicted: bool,
}

impl State {
    fn deadline(&self, limits: Limits) -> Option<(Instant, Limit)> {
        let quiet = if !self.served {
            Some((self.started + limits.header, Limit::Header))
        } else if self.in_flight == 0 {
            Some((self.quiet_since + limits.idle, Limit::Idle))
        } else {
            None
        };
        let send = self.waits.values().min().map(|since| (*since + limits.send, Limit::Send));
        quiet.into_iter().chain(send).min()
    }
}

impl Connection {
    fn new(limits: Limits, quieted: Arc<Notify>) -> Self {
        let now = Instant::now();
        Self {
            state: Mutex::new(State {
                started: now,
                served: false,
                in_flight: 0,
                quiet_since: now,
                next: 0,
                waits: HashMap::new(),
                evicted: false,
            }),
            limits,
            changed: Notify::new(),
            quieted,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("connection lock")
    }

    // a request that arrives before the driver honours an eviction declines
    // it, so the accept loop picks again
    pub(super) fn begin(self: &Arc<Self>) -> Request {
        let mut state = self.state();
        state.served = true;
        state.in_flight += 1;
        let id = state.next;
        state.next += 1;
        let declined = std::mem::take(&mut state.evicted);
        drop(state);
        if declined {
            self.quieted.notify_one();
        }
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
            self.quieted.notify_one();
        }
    }

    fn evict(&self) -> bool {
        let mut state = self.state();
        if state.in_flight > 0 {
            return false;
        }
        state.evicted = true;
        drop(state);
        self.changed.notify_one();
        true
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
            let (evicted, deadline) = {
                let state = self.state();
                (state.evicted, state.deadline(self.limits))
            };
            if evicted {
                tracing::debug!(
                    "closing the connection longest without a request to admit one at HTTP_MAX_CONNECTIONS"
                );
                return;
            }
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

pub(super) fn max_connections(options: &ServerOptions, slots: u32) -> usize {
    options
        .max_connections
        .map_or_else(|| default_max_connections(descriptor_limit(), slots), usize::from)
}

// half the descriptors leaves the rest for guests' outgoing connections and
// files; twice the slots lets a kept-alive connection wait beside each busy one
fn default_max_connections(descriptors: Option<u64>, slots: u32) -> usize {
    let allowance = u64::from(slots) * 2;
    let cap = descriptors.map_or(allowance, |descriptors| (descriptors / 2).min(allowance));
    usize::try_from(cap.max(1)).unwrap_or(usize::MAX)
}

#[cfg(unix)]
fn descriptor_limit() -> Option<u64> {
    rustix::process::getrlimit(rustix::process::Resource::Nofile).current
}

#[cfg(not(unix))]
const fn descriptor_limit() -> Option<u64> {
    None
}

// the cap's default is a pure function of the descriptor limit and the gate's
// slots, which no test can vary through the server; the limits and the cap
// themselves are e2e rows in `tests/http.rs`
#[cfg(test)]
mod tests {
    use super::default_max_connections;

    #[test]
    fn common_allowance() {
        assert_eq!(default_max_connections(Some(1024), 1000), 512);
    }

    #[test]
    fn large_allowance() {
        assert_eq!(default_max_connections(Some(1_048_576), 1000), 2000);
    }

    #[test]
    fn unlimited_allowance() {
        assert_eq!(default_max_connections(None, 1000), 2000);
    }
}
