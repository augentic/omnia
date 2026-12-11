//! End-to-end tests for `omnia:websocket`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime. Command
//! exports are driven through `wasi:cli/run`; the `incoming-handler` export
//! is driven in-process through [`WebSocketHandler`], with the events the
//! default backend raises for real peers on a loopback port. The trigger's
//! server runs only where it alone decides the outcome: a busy client, a stop mid-event, an
//! event stream that ends, a listen that fails, and a stop with no handler.
//! The guest asserts what it observes across the
//! boundary (and traps on failure); the host side asserts what each peer
//! receives, and what reached a faulting backend.

#![cfg(not(target_arch = "wasm32"))]

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::{self, BoxFuture};
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use omnia::{
    Connect as _, ExitStatus, FutureResult, Grants, GuestEntry, GuestId, Host, Provides,
    RegistrySource, Runtime, RuntimeOptions,
};
use omnia_test::host::{Deployment, Metrics};
use omnia_wasi_otel::{OtelClient, OtelDefault, WasiOtel};
use omnia_wasi_websocket::{
    ConnectOptions, Endpoint, Error, Event, Events, WasiWebSocket, WebSocketClient,
    WebSocketDefault, WebSocketHandler,
};
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio::sync::{oneshot, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tracing::field::{Field, Visit};
use tracing::subscriber::DefaultGuard;
use tracing::{Event as TracingEvent, Level, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context as LayerContext, Layer, SubscriberExt as _};

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_websocket!();

// `omnia_test`'s bundle holds the default backend alone, and the error row
// runs over a faulting one
#[derive(Clone, Debug)]
struct Backends<W> {
    websocket: W,
    otel: OtelDefault,
}

impl<W> Backends<W> {
    const fn new(websocket: W) -> Self {
        Self {
            websocket,
            otel: OtelDefault,
        }
    }
}

impl<W: WebSocketClient + Clone> Provides<WasiWebSocket> for Backends<W> {
    fn borrow(&mut self) -> &dyn WebSocketClient {
        &self.websocket
    }
}

impl<W: WebSocketClient + Clone> Provides<WasiOtel> for Backends<W> {
    fn borrow(&mut self) -> &dyn OtelClient {
        &self.otel
    }
}

type Peer = WebSocketStream<MaybeTlsStream<TcpStream>>;

// the default backend serving a loopback port under `options`, and its event
// stream, opened before any peer speaks
async fn serve(options: ConnectOptions) -> (WebSocketDefault, SocketAddr, Events) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let addr = listener.local_addr().expect("the bound address");
    let server = WebSocketDefault::with_listener(listener, options).expect("serve the listener");
    let endpoint = server.endpoint().await.expect("endpoint");
    let events = endpoint.events().await.expect("events");
    (server, addr, events)
}

async fn connect(addr: SocketAddr, path: &str) -> Peer {
    let (peer, _response) =
        connect_async(format!("ws://{addr}{path}")).await.expect("peer connects");
    peer
}

async fn next(events: &mut Events) -> Event {
    tokio::time::timeout(Duration::from_secs(5), events.next())
        .await
        .expect("an event reaches the backend")
        .expect("the event stream stays open")
}

async fn receive(peer: &mut Peer) -> Message {
    tokio::time::timeout(Duration::from_secs(5), peer.next())
        .await
        .expect("a frame reaches the peer")
        .expect("the connection stays open")
        .expect("a well-formed frame")
}

async fn quiet(peer: &mut Peer) {
    assert!(
        tokio::time::timeout(Duration::from_millis(200), peer.next()).await.is_err(),
        "nothing else reached the peer"
    );
}

// resolves once the operating system refuses a connection to `addr`
async fn refused(addr: SocketAddr) {
    let refused = async {
        loop {
            match TcpStream::connect(addr).await {
                Err(error) if error.kind() == ErrorKind::ConnectionRefused => break,
                _ => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), refused).await.expect("a connection is refused");
}

#[tokio::test]
async fn websocket_handler_echo() {
    let metrics = Metrics::install();
    let (server, addr, mut events) = serve(ConnectOptions::default()).await;
    // The handler guest exports no `wasi:cli/run`: boot without driving it
    // and dispatch the backend's events through the trigger's in-process
    // handler.
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("the guest exports the websocket handler");

    // an event that names no connection never reaches the guest
    let anonymous = handler.handle(Event::new(b"ping".to_vec())).await;
    assert!(anonymous.is_err(), "an anonymous event is refused");
    assert_eq!(metrics.count("processing_errors"), 1);

    // the guest's own refusal comes back as the handler's error
    let mut first = connect(addr, "/").await;
    first.send(Message::text("")).await.expect("first sends");
    let refused = handler.handle(next(&mut events).await).await.expect_err("refused");
    assert!(format!("{refused:#}").contains("an empty message"), "{refused:#}");
    assert_eq!(metrics.count("processing_errors"), 2);

    // text comes back to its sender as text
    first.send(Message::text("ping")).await.expect("first sends");
    let ping = next(&mut events).await;
    handler.handle(ping.clone()).await.expect("handled");
    assert_eq!(receive(&mut first).await, Message::text("ping"));

    // bytes reach their sender, and every other open connection, as bytes
    let mut second = connect(addr, "/").await;
    second.send(Message::binary(vec![1, 2])).await.expect("second sends");
    let bytes = next(&mut events).await;
    assert_ne!(bytes.socket_addr, ping.socket_addr, "each connection has its own id");
    handler.handle(bytes).await.expect("handled");
    assert_eq!(receive(&mut second).await, Message::binary(vec![1, 2]));
    assert_eq!(receive(&mut first).await, Message::binary(vec![1, 2]));

    quiet(&mut first).await;
    quiet(&mut second).await;

    // every event counts, whether or not it was handled
    assert_eq!(metrics.count("event_counter"), 4);
    runtime.shutdown();
}

#[tokio::test]
async fn full_gate() {
    let metrics = Metrics::install();
    let (server, addr, mut events) = serve(ConnectOptions::default()).await;
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(1),
            ..RuntimeOptions::default()
        })
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("the guest exports the websocket handler");

    let mut peer = connect(addr, "/").await;
    peer.send(Message::text("ping")).await.expect("the peer sends");
    let ping = next(&mut events).await;

    // with the only slot held, the event fails before a store is built
    let guest = runtime.guest(&GuestId::from("guest")).await.expect("the guest loads");
    let lease = runtime.try_lease(guest, "test").expect("the gate is empty");
    let built = runtime.stores_built();
    let refused = handler.handle(ping).await.expect_err("the gate is full");
    assert!(format!("{refused:#}").contains("MAX_CONCURRENT_INVOCATIONS"), "{refused:#}");
    assert_eq!(runtime.stores_built(), built);

    // refusal releases the connection to read again, not the held slot
    peer.send(Message::text("next")).await.expect("the peer sends again");
    let next_event = next(&mut events).await;
    drop(lease);
    handler.handle(next_event).await.expect("handled");
    assert_eq!(receive(&mut peer).await, Message::text("next"));

    // the refusal counts as refused under its trigger, never as a failure, and
    // both deliveries count
    assert_eq!(metrics.count_with("invocations_refused", "trigger", "websocket"), 1);
    assert_eq!(metrics.count("processing_errors"), 0);
    assert_eq!(metrics.count("event_counter"), 2);

    quiet(&mut peer).await;
    runtime.shutdown();
}

// The stop lands while the guest pauses over `slow`. Its echo still reaches
// the peer, the message sent after the stop is never read, and `run` returns
// once the event is handled.
#[tokio::test]
async fn stop_in_flight() {
    let (server, addr, _) = serve(ConnectOptions::default()).await;
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let built = runtime.stores_built();
    let mut peer = connect(addr, "/").await;

    // the server refuses a new client while the guest still handles the event
    let stop = async {
        peer.send(Message::text("slow")).await.expect("the peer sends");
        in_flight(&runtime).await;
        runtime.shutdown();
        refused(addr).await;
        assert_eq!(runtime.invocations().in_flight, 1, "the guest still handles the event");
        peer.send(Message::text("late")).await.expect("the peer sends");
    };
    let (outcome, ()) = tokio::join!(WasiWebSocket::run(&runtime), stop);
    outcome.expect("a stopped server returns Ok");

    assert_eq!(receive(&mut peer).await, Message::text("slow"));
    quiet(&mut peer).await;
    assert_eq!(runtime.stores_built(), built + 1);

    runtime.shutdown();
}

// resolves once an invocation holds a slot of the concurrency gate
async fn in_flight<B: omnia::Backends>(runtime: &Runtime<B>) {
    let held = async {
        while runtime.invocations().in_flight == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), held).await.expect("an invocation takes a slot");
}

// No guest takes events, yet the listen still runs, so a taken address fails
// the trigger.
#[tokio::test]
async fn port_taken() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let addr = taken.local_addr().expect("the bound address").to_string();
    let options = ConnectOptions {
        socket_addr: addr.clone(),
        ..ConnectOptions::default()
    };
    let server = WebSocketDefault::connect_with(options).await.expect("connecting binds nothing");
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_CLOSE)
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");

    let error = WasiWebSocket::run(&runtime).await.expect_err("a taken address fails the trigger");
    let detail = format!("{error:#}");
    assert!(detail.contains(&addr) && detail.contains("WEBSOCKET_ADDR"), "{detail}");

    runtime.shutdown();
}

// No guest takes events, so the trigger returns at once, but the server
// accepts until the runtime stops.
#[tokio::test]
async fn stop_inert() {
    let (server, addr, events) = serve(ConnectOptions::default()).await;
    drop(events);
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_CLOSE)
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let (warnings, _guard) = Warnings::install();
    WasiWebSocket::run(&runtime).await.expect("an inert trigger returns Ok");

    // a message nothing takes is the client's doing, not the operator's
    let mut peer = connect(addr, "/").await;
    peer.send(Message::text("ping")).await.expect("the peer sends");
    peer.send(Message::text("again")).await.expect("the peer sends again");
    quiet(&mut peer).await;
    peer.send(Message::Close(None)).await.expect("the peer closes");
    assert_eq!(receive(&mut peer).await, Message::Close(None));
    assert_eq!(warnings.routes(), []);

    runtime.shutdown();
    refused(addr).await;
    runtime.shutdown();
}

// wraps the default backend and ends its event stream once `ended` is set, as
// a backend that loses its transport mid-run does
#[derive(Clone, Debug)]
struct Ended {
    inner: WebSocketDefault,
    ended: watch::Receiver<bool>,
}

impl WebSocketClient for Ended {
    fn endpoint(&self) -> FutureResult<Arc<dyn Endpoint>> {
        let endpoint = self.clone();
        async move { Ok(Arc::new(endpoint) as Arc<dyn Endpoint>) }.boxed()
    }
}

// forwards no `handled`, as a wrapper written before acknowledgements would
impl Endpoint for Ended {
    fn events(&self) -> FutureResult<Events> {
        let events = self.inner.events();
        let mut ended = self.ended.clone();
        async move {
            let cut = async move {
                let _ = ended.wait_for(|&done| done).await;
            };
            Ok(Box::pin(events.await?.take_until(cut)) as Events)
        }
        .boxed()
    }

    fn send(&self, event: Event, sockets: Option<Vec<String>>) -> FutureResult<()> {
        self.inner.send(event, sockets)
    }

    fn broadcast(&self, event: Event, except: Vec<String>) -> FutureResult<()> {
        self.inner.broadcast(event, except)
    }

    fn exists(&self, connection: String) -> FutureResult<bool> {
        self.inner.exists(connection)
    }
}

// The event stream ends while the guest pauses over `slow`. Its echo still
// reaches the peer, the message sent after is never read, and `run` then
// fails so the orchestrator restarts the process.
#[tokio::test]
async fn events_end() {
    let (server, addr, _) = serve(ConnectOptions::default()).await;
    let (end, ended) = watch::channel(false);
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .boot(Backends::new(Ended { inner: server, ended }), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let built = runtime.stores_built();
    let mut peer = connect(addr, "/").await;

    let cut = async {
        peer.send(Message::text("slow")).await.expect("the peer sends");
        in_flight(&runtime).await;
        end.send_replace(true);
        peer.send(Message::text("late")).await.expect("the peer sends");
    };
    let (outcome, ()) = tokio::join!(WasiWebSocket::run(&runtime), cut);
    let error = outcome.expect_err("an ended event stream fails the server");
    assert!(format!("{error:#}").contains("event stream ended"), "unexpected error: {error:#}");

    assert_eq!(receive(&mut peer).await, Message::text("slow"));
    quiet(&mut peer).await;
    assert_eq!(runtime.stores_built(), built + 1);

    runtime.shutdown();
}

// A backend that wraps the default one and inherits `handled` still lets each
// connection read its next message once the last is handled.
#[tokio::test]
async fn wrapped_backend() {
    let (server, addr, mut events) = serve(ConnectOptions::default()).await;
    let (_end, ended) = watch::channel(false);
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .boot(Backends::new(Ended { inner: server, ended }), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("the guest exports the websocket handler");

    let mut peer = connect(addr, "/").await;
    for text in ["one", "two"] {
        peer.send(Message::text(text)).await.expect("the peer sends");
    }
    for text in ["one", "two"] {
        handler.handle(next(&mut events).await).await.expect("handled");
        assert_eq!(receive(&mut peer).await, Message::text(text));
    }

    quiet(&mut peer).await;
    runtime.shutdown();
}

const DEADLINE_ECHO_PACKAGE: &str = "test:deadline-echo@1.0.0";

// a registry that answers its one request when the scenario releases it
struct SlowRegistry {
    package: &'static str,
    bytes: Vec<u8>,
    wait: Mutex<Option<BoxFuture<'static, ()>>>,
}

impl RegistrySource for SlowRegistry {
    fn acquire<'a>(
        &'a self, package: &'a str, endpoint: Option<&'a str>, grants: &'a Grants,
    ) -> BoxFuture<'a, Result<Vec<u8>, omnia::Error>> {
        Box::pin(async move {
            assert_eq!(package, self.package);
            assert_eq!(endpoint, None, "a declared package names no registry of its own");
            assert_eq!(
                *grants,
                Grants::all(),
                "a declared package is the deployment's word, held to no guest's grants"
            );
            let wait = self.wait.lock().expect("registry script").take().expect("one request");
            wait.await;
            Ok(self.bytes.clone())
        })
    }
}

#[tokio::test]
async fn busy_client() {
    const PACKAGE: &str = "test:handler-echo@1.0.0";
    const SLOW: [&str; 3] = ["slow:one", "slow:two", "slow:three"];

    let metrics = Metrics::install();
    let (server, addr, _) = serve(ConnectOptions::default()).await;
    let (loading, started) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let registry = SlowRegistry {
        package: PACKAGE,
        bytes: std::fs::read(test_programs::WEBSOCKET_HANDLER_ECHO).expect("guest bytes"),
        wait: Mutex::new(Some(
            async move {
                loading.send(()).expect("the clients are waiting");
                wait.await.expect("the clients have sent");
            }
            .boxed(),
        )),
    };
    let runtime = Deployment::new()
        .entry(GuestEntry::package(PACKAGE).route_websocket("busy"))
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(2),
            ..RuntimeOptions::default()
        })
        .boot(Backends::new(server), |deployment| {
            deployment.registry_source(registry);
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");

    let clients = async {
        let mut busy = connect(addr, "/busy").await;
        let mut other = connect(addr, "/busy").await;
        busy.send(Message::text(SLOW[0])).await.expect("the first peer sends");
        started.await.expect("the first event loads the guest");

        // the other connection reaches the handler while the guest loads
        other.send(Message::text("other")).await.expect("the second peer sends");
        while metrics.count("event_counter") < 2 {
            tokio::task::yield_now().await;
        }

        // the busy connection's later messages wait unread
        for &text in &SLOW[1..] {
            busy.send(Message::text(text)).await.expect("the first peer sends again");
        }
        release.send(()).expect("release the package");
        assert_eq!(receive(&mut other).await, Message::text("other"));
        for text in SLOW {
            assert_eq!(receive(&mut busy).await, Message::text(text));
        }
        runtime.shutdown();
    };
    let (outcome, ()) = tokio::join!(WasiWebSocket::run(&runtime), async {
        tokio::time::timeout(Duration::from_secs(30), clients).await.expect("clients finish");
    });
    outcome.expect("the trigger stops");
    assert_eq!(metrics.count("invocations_refused"), 0);
}

// Dropping `handle` while its guest loads still lets the connection read its
// next message.
#[tokio::test]
async fn cancelled_handle() {
    const PACKAGE: &str = "test:handler-echo@1.0.0";

    let (server, addr, mut events) = serve(ConnectOptions::default()).await;
    let (loading, started) = oneshot::channel();
    let registry = SlowRegistry {
        package: PACKAGE,
        bytes: Vec::new(),
        wait: Mutex::new(Some(
            async move {
                loading.send(()).expect("the test is waiting");
                future::pending::<()>().await;
            }
            .boxed(),
        )),
    };
    let runtime = Deployment::new()
        .entry(GuestEntry::package(PACKAGE).route_websocket("busy"))
        .boot(Backends::new(server), |deployment| {
            deployment.registry_source(registry);
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("a guest takes the websocket route");

    let mut peer = connect(addr, "/busy").await;
    peer.send(Message::text("first")).await.expect("the peer sends");
    let first = next(&mut events).await;
    tokio::select! {
        _ = handler.handle(first) => panic!("the guest never finishes loading"),
        started = started => started.expect("the event loads the guest"),
    }

    peer.send(Message::text("second")).await.expect("the peer sends again");
    assert_eq!(next(&mut events).await.data, b"second");
    runtime.shutdown();
}

// A declared guest loads at its first event, and the registry takes `LOAD` to
// answer, so a deadline counted from the slot lies at least `LOAD` past the
// event's arrival.
#[tokio::test]
async fn websocket_deadline_echo() {
    const LOAD: Duration = Duration::from_millis(300);
    const GUEST_TIMEOUT: Duration = Duration::from_secs(30);

    let (server, addr, mut events) = serve(ConnectOptions::default()).await;
    let bytes = std::fs::read(test_programs::WEBSOCKET_DEADLINE_ECHO).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::package(DEADLINE_ECHO_PACKAGE).route_websocket("deadline"))
        .guest_timeout(GUEST_TIMEOUT)
        .boot(Backends::new(server), |deployment| {
            deployment.registry_source(SlowRegistry {
                package: DEADLINE_ECHO_PACKAGE,
                bytes,
                wait: Mutex::new(Some(async { tokio::time::sleep(LOAD).await }.boxed())),
            });
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("a guest takes the websocket route");

    let mut peer = connect(addr, "/deadline").await;
    peer.send(Message::text("deadline")).await.expect("the peer sends");
    let event = next(&mut events).await;

    let earliest = epoch_millis(SystemTime::now() + LOAD + GUEST_TIMEOUT);
    handler.handle(event).await.expect("handled");
    let latest = epoch_millis(SystemTime::now() + GUEST_TIMEOUT);

    let Message::Text(deadline) = receive(&mut peer).await else {
        panic!("the deadline reaches the peer as text");
    };
    let deadline: u64 = deadline.as_str().parse().expect("milliseconds since the epoch");
    assert!((earliest..=latest).contains(&deadline), "{deadline}");

    quiet(&mut peer).await;
    runtime.shutdown();
}

// records the `route` of each warning or error `omnia_wasi_websocket` logs on
// the test's thread, for as long as the guard lives
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<Option<String>>>>);

impl Warnings {
    fn install() -> (Self, DefaultGuard) {
        let warnings = Self::default();
        let guard = tracing::subscriber::set_default(Registry::default().with(warnings.clone()));
        (warnings, guard)
    }

    fn routes(&self) -> Vec<Option<String>> {
        self.0.lock().expect("warnings recorded").clone()
    }
}

impl<S: Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &TracingEvent<'_>, _: LayerContext<'_, S>) {
        struct Route(Option<String>);

        impl Visit for Route {
            fn record_str(&mut self, field: &Field, value: &str) {
                if field.name() == "route" {
                    self.0 = Some(value.to_owned());
                }
            }

            fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
        }

        // a level above `WARN` is a more verbose one
        let metadata = event.metadata();
        if *metadata.level() > Level::WARN || !metadata.target().starts_with("omnia_wasi_websocket")
        {
            return;
        }
        let mut route = Route(None);
        event.record(&mut route);
        self.0.lock().expect("warnings recorded").push(route.0);
    }
}

#[tokio::test]
async fn websocket_route_echo() {
    let rooms = std::fs::read(test_programs::WEBSOCKET_ROUTE_ECHO).expect("route echo bytes");
    let clock = std::fs::read(test_programs::WEBSOCKET_DEADLINE_ECHO).expect("deadline echo bytes");
    let (server, addr, mut events) = serve(ConnectOptions::default()).await;
    let runtime = Deployment::new()
        .entry(GuestEntry::new("rooms", rooms).route_websocket("rooms.*"))
        .entry(GuestEntry::new("clock", clock).route_websocket("clock"))
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("a guest takes a websocket route");

    let mut general = connect(addr, "/rooms/general").await;
    general.send(Message::text("ping")).await.expect("the peer sends");
    let general_event = next(&mut events).await;
    assert_eq!(general_event.route.as_deref(), Some("rooms.general"));
    handler.handle(general_event).await.expect("handled");
    assert_eq!(receive(&mut general).await, Message::text("rooms.general"));

    let mut lobby = connect(addr, "/rooms/lobby/?since=1").await;
    lobby.send(Message::text("ping")).await.expect("the peer sends");
    let lobby_event = next(&mut events).await;
    assert_eq!(lobby_event.route.as_deref(), Some("rooms.lobby"));
    handler.handle(lobby_event).await.expect("handled");
    assert_eq!(receive(&mut lobby).await, Message::text("rooms.lobby"));

    let mut clock = connect(addr, "/clock").await;
    clock.send(Message::text("ping")).await.expect("the peer sends");
    handler.handle(next(&mut events).await).await.expect("handled");
    let Message::Text(deadline) = receive(&mut clock).await else {
        panic!("the deadline reaches the peer as text");
    };
    let deadline: u64 = deadline.parse().expect("milliseconds since the epoch");
    assert!(deadline > 1_000_000_000_000, "{deadline}");

    let mut elsewhere = connect(addr, "/elsewhere").await;
    elsewhere.send(Message::text("ping")).await.expect("the peer sends");
    let missed = next(&mut events).await;
    assert_eq!(missed.route.as_deref(), Some("elsewhere"));
    let mut root = connect(addr, "/").await;
    root.send(Message::text("ping")).await.expect("the peer sends");
    let bare = next(&mut events).await;
    assert_eq!(bare.route, None);

    // both misses are decided before they wait, on the thread that records
    let (warnings, _guard) = Warnings::install();
    handler
        .handle(missed)
        .now_or_never()
        .expect("a miss is decided before it waits")
        .expect("dropped");
    handler
        .handle(bare)
        .now_or_never()
        .expect("a miss is decided before it waits")
        .expect("dropped");
    assert_eq!(warnings.routes(), [Some("elsewhere".to_owned())]);

    quiet(&mut general).await;
    quiet(&mut lobby).await;
    quiet(&mut clock).await;
    quiet(&mut elsewhere).await;
    quiet(&mut root).await;
    runtime.shutdown();
}

fn epoch_millis(instant: SystemTime) -> u64 {
    let since_epoch = instant.duration_since(UNIX_EPOCH).expect("after the epoch");
    u64::try_from(since_epoch.as_millis()).expect("fits in u64 milliseconds")
}

#[tokio::test]
async fn direct_readers() {
    let (server, addr, mut reader) = serve(ConnectOptions::default()).await;
    let mut observer = server.events().await.expect("second subscription");
    let mut peer = connect(addr, "/").await;
    peer.send(Message::text("one")).await.expect("first send");
    peer.send(Message::text("two")).await.expect("second send");

    let first = next(&mut reader).await;
    assert_eq!(next(&mut observer).await.data, first.data);
    server.handled(&first);
    tokio::time::timeout(Duration::from_millis(200), reader.next())
        .await
        .expect_err("the observer has not acknowledged the first message");

    // unsubscribing releases only this observer's outstanding delivery
    drop(observer);
    let second = next(&mut reader).await;
    assert_eq!(second.data, b"two");
    server.handled(&second);
    peer.send(Message::Close(None)).await.expect("the peer closes");
    assert_eq!(receive(&mut peer).await, Message::Close(None));
}

#[tokio::test]
async fn websocket_close() {
    let (server, addr, mut events) = serve(ConnectOptions::default()).await;

    // each peer speaks first, so the test learns its connection's id
    let mut first = connect(addr, "/").await;
    first.send(Message::text("hello")).await.expect("the first peer sends");
    let event = next(&mut events).await;
    server.handled(&event);
    let one = event.socket_addr.expect("the event names its connection");
    let mut second = connect(addr, "/").await;
    second.send(Message::text("hello")).await.expect("the second peer sends");
    let event = next(&mut events).await;
    server.handled(&event);
    let two = event.socket_addr.expect("the event names its connection");

    let status = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_CLOSE)
        .args([one, two])
        .run_host::<WasiWebSocket, _>(Backends::new(server))
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest failed");

    let done = CloseFrame {
        code: CloseCode::Normal,
        reason: "done".into(),
    };
    assert_eq!(receive(&mut first).await, Message::text("both"));
    assert_eq!(receive(&mut first).await, Message::Close(Some(done)));
    assert_eq!(receive(&mut second).await, Message::text("both"));
    quiet(&mut second).await;
}

// A connection that never handshakes holds the only place until its timeout,
// so a client meanwhile is refused, and one after is served.
#[tokio::test]
async fn silent_peer() {
    let options = ConnectOptions {
        max_connections: NonZeroUsize::MIN,
        handshake_timeout: Duration::from_millis(200),
        ..ConnectOptions::default()
    };
    let (server, addr, mut events) = serve(options).await;
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("the guest exports the websocket handler");
    let (warnings, _guard) = Warnings::install();

    // the kernel queues both, and the server accepts the silent one first
    let mut silent = TcpStream::connect(addr).await.expect("the silent peer connects");
    let turned_away =
        tokio::time::timeout(Duration::from_secs(5), connect_async(format!("ws://{addr}/")))
            .await
            .expect("the refusal is prompt");
    assert!(turned_away.is_err(), "a client past the cap gets no handshake");

    let mut byte = [0_u8; 1];
    let closed = tokio::time::timeout(Duration::from_secs(5), silent.read(&mut byte))
        .await
        .expect("the server closes the silent connection");
    assert!(matches!(closed, Ok(0) | Err(_)), "the silent peer read {closed:?}");

    let mut peer = connect(addr, "/").await;
    peer.send(Message::text("ping")).await.expect("the peer sends");
    handler.handle(next(&mut events).await).await.expect("handled");
    assert_eq!(receive(&mut peer).await, Message::text("ping"));
    quiet(&mut peer).await;
    assert_eq!(warnings.routes(), []);

    runtime.shutdown();
}

#[tokio::test]
async fn oversized_message() {
    let options = ConnectOptions {
        max_message_bytes: NonZeroUsize::new(1024).expect("non-zero"),
        ..ConnectOptions::default()
    };
    let (server, addr, mut events) = serve(options).await;
    let runtime = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_HANDLER_ECHO)
        .boot(Backends::new(server), |deployment| {
            deployment.host::<WasiWebSocket>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = WebSocketHandler::new(&runtime)
        .expect("websocket routes consistent")
        .expect("the guest exports the websocket handler");
    let (warnings, _guard) = Warnings::install();

    let mut peer = connect(addr, "/").await;
    let fits = "a".repeat(1024);
    peer.send(Message::text(fits.clone())).await.expect("the peer sends");
    handler.handle(next(&mut events).await).await.expect("handled");
    assert_eq!(receive(&mut peer).await, Message::text(fits));

    peer.send(Message::text("a".repeat(1025))).await.expect("the peer sends");
    let Message::Close(Some(frame)) = receive(&mut peer).await else {
        panic!("the server closes the connection");
    };
    assert_eq!(frame.code, CloseCode::Size);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), events.next()).await.is_err(),
        "the long message reaches no guest"
    );
    assert_eq!(warnings.routes(), []);

    runtime.shutdown();
}

#[test]
fn unset_settings() {
    let options = ConnectOptions::load_from(|_| None).expect("defaults load");
    assert_eq!(options.socket_addr, "0.0.0.0:8081");
    assert_eq!(options.max_connections.get(), 1024);
    assert_eq!(options.max_message_bytes.get(), 1_048_576);
    assert_eq!(options.handshake_timeout, Duration::from_secs(10));
}

// `0` would refuse every connection or message, so startup refuses it rather
// than reading it as no limit.
#[test]
fn zero_settings() {
    for name in ["WEBSOCKET_MAX_CONNECTIONS", "WEBSOCKET_MAX_MESSAGE_BYTES"] {
        let error = ConnectOptions::load_from(|key| (key == name).then(|| "0".to_owned()))
            .expect_err("a zero setting is refused");
        let detail = format!("{error:#}");
        assert!(detail.contains(name), "{detail}");
    }
}

// fails every send with the kind its first connection is named for,
// recording each send's connections so the run's exchanges are pinned
#[derive(Clone, Debug, Default)]
struct Faulting {
    sent: Arc<Mutex<Vec<Vec<String>>>>,
}

impl WebSocketClient for Faulting {
    fn endpoint(&self) -> FutureResult<Arc<dyn Endpoint>> {
        let endpoint = self.clone();
        async move { Ok(Arc::new(endpoint) as Arc<dyn Endpoint>) }.boxed()
    }
}

impl Endpoint for Faulting {
    fn events(&self) -> FutureResult<Events> {
        unreachable!("a command-only guest leaves the trigger inert")
    }

    fn send(&self, _event: Event, sockets: Option<Vec<String>>) -> FutureResult<()> {
        let sockets = sockets.expect("a send names its connections");
        self.sent.lock().expect("sent connections").push(sockets.clone());
        let fault = match sockets.first().map(String::as_str) {
            Some("not-found") => Error::NotFound("not found by the suite".to_owned()).into(),
            Some("denied") => Error::Denied("denied by the suite".to_owned()).into(),
            Some("invalid") => Error::Invalid("invalid in the suite".to_owned()).into(),
            Some("unsupported") => Error::Unsupported("unsupported by the suite".to_owned()).into(),
            Some("unavailable") => Error::Unavailable("unavailable in the suite".to_owned()).into(),
            _ => anyhow::anyhow!("an untyped backend failure"),
        };
        async move { Err(fault) }.boxed()
    }
}

#[tokio::test]
async fn websocket_error_codes() {
    let backends = Backends::new(Faulting::default());

    let status = Deployment::new()
        .guest("guest", test_programs::WEBSOCKET_ERROR_CODES)
        .run_host::<WasiWebSocket, _>(backends.clone())
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest failed");

    // the host refused every other call before it reached the backend, and
    // a send to two connections reached it once
    let sent = backends.websocket.sent.lock().expect("sent connections").clone();
    assert_eq!(
        sent,
        [
            vec!["not-found"],
            vec!["denied"],
            vec!["invalid"],
            vec!["unsupported"],
            vec!["unavailable"],
            vec!["other"],
            vec!["unavailable", "other"],
        ]
    );
}
