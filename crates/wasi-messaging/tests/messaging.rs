//! End-to-end tests for `omnia:messaging`: the scenarios run real guest
//! components from `crates/test-programs` through the omnia runtime over the
//! in-memory broker. Command exports are driven through `wasi:cli/run`; the
//! `incoming-handler` export is driven in-process through
//! [`MessagingHandler`], bypassing the backend's delivery loop, and through
//! the default broker's own [`Endpoint::consume`]. The trigger's server runs
//! only where it alone decides the outcome: a stop mid-delivery, and a
//! consumer that ends. The guest asserts what it observes across the
//! boundary (and traps on failure); the host side asserts what reached the
//! broker, from a subscription opened before the guest runs, and the typed
//! outcome the handler returns. The bound [`dispatch`] keeps is asserted over
//! a scripted [`Handler`] alone, since no guest sees a message the loop has
//! not read.

#![cfg(not(target_arch = "wasm32"))]

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::future::{self, BoxFuture};
use futures::{FutureExt as _, StreamExt as _, stream};
use omnia::{
    AcquireError, ExitStatus, Grants, GuestEntry, GuestId, Host, Provides, RegistrySource, Runtime,
    RuntimeOptions, SourceSpec,
};
use omnia_test::host::{Backends, Deployment, precompiled};
use omnia_wasi_messaging::{
    Endpoint, Error, FutureResult, HandleError, Handler, Message, MessagingClient,
    MessagingHandler, Metadata, Reply, WasiMessaging, dispatch,
};
use omnia_wasi_otel::WasiOtel;
use tokio::sync::mpsc;

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_messaging!();

// A backend whose consumer has already given up, as librdkafka presents a
// consumer it has abandoned; everything else is a no-op.
#[derive(Clone, Debug)]
struct EndedBroker;

impl MessagingClient for EndedBroker {
    fn endpoint(&self) -> FutureResult<Arc<dyn Endpoint>> {
        async { Ok(Arc::new(Self) as Arc<dyn Endpoint>) }.boxed()
    }
}

impl Endpoint for EndedBroker {
    fn consume(&self, _handler: Arc<dyn Handler>) -> FutureResult<()> {
        async { Ok(()) }.boxed()
    }

    fn send(&self, _topic: String, _message: Message) -> FutureResult<()> {
        async { Ok(()) }.boxed()
    }

    fn request(
        &self, _topic: String, _message: Message, _timeout: Option<Duration>,
    ) -> FutureResult<Message> {
        async { Ok(Message::default()) }.boxed()
    }
}

async fn boot<B>(deployment: &Deployment, backends: B) -> Runtime<B>
where
    B: omnia::Backends,
    WasiMessaging: Host<B>,
    WasiOtel: Host<B>,
{
    deployment
        .boot(backends, |deployment| {
            deployment.host::<WasiMessaging>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots")
}

fn handler<B: Provides<WasiMessaging>>(runtime: &Runtime<B>) -> MessagingHandler<B> {
    MessagingHandler::new(runtime)
        .expect("messaging routes consistent")
        .expect("a guest exports the messaging handler")
}

// `guest` as the sole guest, so it is the catch-all for every topic.
fn sole(guest: impl Into<SourceSpec>) -> Deployment {
    Deployment::new().guest("guest", guest)
}

// booted by most tests here, so compiled once
fn produce_handle() -> SourceSpec {
    precompiled(test_programs::MESSAGING_PRODUCE_HANDLE).expect("the guest precompiles")
}

// Explicit routes: `guest` handles `orders`, and `absent` — declared from a
// path that does not exist, so it loads (and fails) at first use — handles
// `absent`; any other topic has no route.
fn routed() -> Deployment {
    let absent = std::env::temp_dir().join("omnia-messaging-absent-guest.wasm");
    Deployment::new()
        .entry(
            GuestEntry::new("guest", test_programs::MESSAGING_PRODUCE_HANDLE)
                .route_messaging("orders"),
        )
        .entry(GuestEntry::new("absent", absent).route_messaging("absent"))
}

fn order(topic: &str) -> Message {
    let mut message = Message::new(b"order-1".to_vec());
    topic.clone_into(&mut message.topic);
    message
}

async fn run_guest(wasm: &str, backends: Backends) {
    let status = Deployment::new()
        .guest("guest", wasm)
        .run_host::<WasiMessaging, _>(backends)
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest `{wasm}` failed");
}

async fn next(stream: &mut omnia_wasi_messaging::Subscriptions) -> Message {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a message reaches the subscription")
        .expect("the broker stays open")
}

fn metadata(message: &Message) -> Vec<(String, String)> {
    let mut pairs: Vec<_> = message
        .metadata
        .as_ref()
        .map_or_default(|md| md.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    pairs.sort();
    pairs
}

#[tokio::test]
async fn messaging_produce_handle() {
    let backends = Backends::defaults().await;
    // The in-memory broker fans out only to live subscribers: subscribe
    // before the guest publishes, or the message is dropped.
    let mut stream = backends.messaging.subscribe();

    // The guest exports both `wasi:cli/run` and the incoming handler: boot
    // without driving either, then drive each export in turn.
    let runtime = boot(&sole(produce_handle()), backends).await;
    let handler = handler(&runtime);

    // Producer: the one message the command sent reached the broker on its
    // topic, its content type and key carried as the metadata entries of
    // those names, beside the guest's own entry.
    let status = runtime.run_command().await.expect("command runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    let mut sent = next(&mut stream).await;
    assert_eq!(sent.topic, "orders");
    assert_eq!(sent.payload, b"order-1");
    assert_eq!(
        metadata(&sent),
        [
            ("content-type".to_owned(), "text/plain".to_owned()),
            ("key".to_owned(), "customer-1".to_owned()),
            ("tenant".to_owned(), "acme".to_owned()),
        ]
    );
    assert!(sent.reply.is_none(), "a plain send names no reply topic");

    // Incoming handler: the broker's message, now carrying a reply topic,
    // dispatches through the sole-exporter catch-all to the guest, which
    // asserts its typed fields came back and replies to that address.
    sent.reply = Some(Reply {
        topic: "orders.reply".to_owned(),
    });
    handler.handle(sent).await.expect("handled");
    let reply = next(&mut stream).await;
    assert_eq!(reply.topic, "orders.reply");
    assert_eq!(reply.payload, b"handled");

    runtime.shutdown();
}

#[tokio::test]
async fn messaging_keyed() {
    let backends = Backends::defaults().await;
    let mut stream = backends.messaging.subscribe();
    let runtime = boot(&sole(test_programs::MESSAGING_KEYED), backends).await;
    let handler = handler(&runtime);

    // Producer: the message's key crossed as the `key` metadata entry,
    // beside the header the guest set.
    let status = runtime.run_command().await.expect("command runs");
    assert_eq!(status, ExitStatus::SUCCESS);
    let mut sent = next(&mut stream).await;
    assert_eq!(sent.topic, "orders");
    assert_eq!(sent.payload, b"order-7");
    assert_eq!(
        metadata(&sent),
        [("key".to_owned(), "customer-7".to_owned()), ("tenant".to_owned(), "acme".to_owned())]
    );

    // Incoming handler: the guest's router finds the key and the reply topic
    // on the delivery, and reads the host's deadline rather than a
    // `Deadline` entry it carried.
    sent.metadata.get_or_insert_default().insert("Deadline".to_owned(), "1".to_owned());
    sent.reply = Some(Reply {
        topic: "orders.reply".to_owned(),
    });
    handler.handle(sent).await.expect("handled");

    runtime.shutdown();
}

// A guest's settlement comes back as its own outcome, carrying the guest's
// reason and delay, rather than flattened into success or mistaken for a trap.
#[tokio::test]
async fn messaging_handle_err() {
    let runtime =
        boot(&sole(test_programs::MESSAGING_HANDLE_ERR), Backends::defaults().await).await;
    let handler = handler(&runtime);

    let error = handler.handle(order("orders")).await.expect_err("the guest releases the order");
    assert!(
        matches!(
            &error,
            HandleError::Released { reason, delay: Some(delay) }
                if reason == "released orders" && *delay == Duration::from_millis(250)
        ),
        "unexpected error: {error}"
    );

    runtime.shutdown();
}

#[tokio::test]
async fn guest_trap() {
    let runtime = boot(&sole(produce_handle()), Backends::defaults().await).await;
    let handler = handler(&runtime);

    // the guest asserts on `order-1`; any other payload trips its assert
    let mut message = Message::new(b"not-the-order".to_vec());
    message.topic = "orders".to_owned();
    let error = handler.handle(message).await.expect_err("a trapping guest is an error");
    assert!(matches!(error, HandleError::Trapped(_)), "unexpected error: {error}");

    runtime.shutdown();
}

// The bound on a hung handler is the deployment's guest timeout, and the
// outcome names it rather than reading as a trap.
#[tokio::test]
async fn messaging_handle_sleep() {
    const TIMEOUT: Duration = Duration::from_millis(50);

    let deployment = sole(test_programs::MESSAGING_HANDLE_SLEEP).guest_timeout(TIMEOUT);
    let runtime = boot(&deployment, Backends::defaults().await).await;
    let handler = handler(&runtime);

    let error = handler.handle(order("orders")).await.expect_err("a hung guest is an error");
    assert!(
        matches!(error, HandleError::TimedOut(timeout) if timeout == TIMEOUT),
        "unexpected error: {error}"
    );

    runtime.shutdown();
}

// The guest sleeps two seconds, its guest timeout here, and the paused clock
// fires its sleep and its deadline on one tick. A call that returns as its
// deadline passes has returned in time. The epoch ticks on the real clock, and
// a tick at that instant would make the guest pause once more.
#[tokio::test(start_paused = true)]
async fn sleep_to_deadline() {
    const SLEEP: Duration = Duration::from_secs(2);

    let deployment = sole(test_programs::MESSAGING_HANDLE_SLEEP)
        .options(RuntimeOptions {
            epoch_tick: Duration::from_hours(1),
            ..RuntimeOptions::default()
        })
        .guest_timeout(SLEEP);
    let runtime = boot(&deployment, Backends::defaults().await).await;
    let handler = handler(&runtime);

    handler.handle(order("orders")).await.expect("the guest returns at its deadline");

    runtime.shutdown();
}

// The guest's timeout counts from when its delivery takes a slot, so a delivery
// that waited one timeout for the gate still runs a whole timeout after it.
#[tokio::test]
async fn queued_delivery() {
    const TIMEOUT: Duration = Duration::from_millis(100);

    let deployment = sole(test_programs::MESSAGING_HANDLE_SLEEP)
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(1),
            ..RuntimeOptions::default()
        })
        .guest_timeout(TIMEOUT);
    let runtime = boot(&deployment, Backends::defaults().await).await;
    let handler = handler(&runtime);

    // the test holds the only slot for one timeout, and the delivery waits
    let guest = runtime.guest(&GuestId::from("guest")).await.expect("the guest loads");
    let lease = runtime.try_lease(guest, "test").expect("the gate is empty");
    let started = Instant::now();
    let release = async {
        tokio::time::sleep(TIMEOUT).await;
        assert_eq!(runtime.invocations().waiting, 1);
        drop(lease);
    };
    let ((), outcome) = tokio::join!(release, handler.handle(order("orders")));

    let error = outcome.expect_err("a hung guest is an error");
    assert!(
        matches!(error, HandleError::TimedOut(timeout) if timeout == TIMEOUT),
        "unexpected error: {error}"
    );
    assert!(started.elapsed() >= TIMEOUT * 2, "done after {:?}", started.elapsed());

    runtime.shutdown();
}

// Unset, messaging's share is half the gate. Two of the five deliveries hold
// slots and three wait off the gate, so a request still finds one free.
#[tokio::test]
async fn delivery_burst() {
    const TIMEOUT: Duration = Duration::from_millis(200);

    let deployment = sole(test_programs::MESSAGING_HANDLE_SLEEP)
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(4),
            ..RuntimeOptions::default()
        })
        .guest_timeout(TIMEOUT);
    let runtime = boot(&deployment, Backends::defaults().await).await;
    let handler = handler(&runtime);
    assert_eq!(handler.max_in_flight().get(), 2);
    let guest = runtime.guest(&GuestId::from("guest")).await.expect("the guest loads");

    // the check lands midway through the first two deliveries
    let burst = future::join_all((0..5).map(|_| handler.handle(order("orders"))));
    let check = async {
        tokio::time::sleep(TIMEOUT / 2).await;
        let gate = runtime.invocations();
        assert_eq!((gate.in_flight, gate.waiting), (2, 0), "{gate:?}");
        assert!(runtime.try_lease(guest, "http").is_some(), "a request finds a slot");
    };
    let (outcomes, ()) = tokio::join!(burst, check);

    for outcome in outcomes {
        assert!(
            matches!(outcome, Err(HandleError::TimedOut(timeout)) if timeout == TIMEOUT),
            "unexpected outcome: {outcome:?}"
        );
    }

    runtime.shutdown();
}

const REPLYING_PACKAGE: &str = "test:replying@1.0.0";

// a registry holding one release, the replying guest's, which it answers
// `delay` after it is asked
struct SlowRegistry {
    bytes: Vec<u8>,
    delay: Duration,
}

impl RegistrySource for SlowRegistry {
    fn acquire<'a>(
        &'a self, package: &'a str, endpoint: Option<&'a str>, grants: &'a Grants,
    ) -> BoxFuture<'a, Result<Vec<u8>, AcquireError>> {
        Box::pin(async move {
            assert_eq!(package, REPLYING_PACKAGE);
            assert_eq!(endpoint, None, "a declared package names no registry of its own");
            assert_eq!(
                *grants,
                Grants::all(),
                "a declared package is the deployment's word, held to no guest's grants"
            );
            tokio::time::sleep(self.delay).await;
            Ok(self.bytes.clone())
        })
    }
}

// A declared guest loads at its first delivery, and the registry takes `LOAD`
// to answer. The delivery holds no slot while its guest loads, so a deadline
// counted from the slot lies at least `LOAD` past the delivery's arrival.
#[tokio::test]
async fn slow_load() {
    const LOAD: Duration = Duration::from_millis(300);
    const GUEST_TIMEOUT: Duration = Duration::from_secs(30);

    let bytes = std::fs::read(test_programs::MESSAGING_REPLYING).expect("guest bytes");
    let backends = Backends::defaults().await;
    let mut stream = backends.messaging.subscribe();
    let runtime = Deployment::new()
        .entry(GuestEntry::package(REPLYING_PACKAGE).route_messaging("deadline"))
        .guest_timeout(GUEST_TIMEOUT)
        .boot(backends, |deployment| {
            deployment.registry_source(SlowRegistry { bytes, delay: LOAD });
            deployment.host::<WasiMessaging>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = handler(&runtime);

    // the check lands midway through the load
    let earliest = epoch_millis(SystemTime::now() + LOAD + GUEST_TIMEOUT);
    let delivered = handler.handle(request("deadline", b"", Some("deadline.reply")));
    let check = async {
        tokio::time::sleep(LOAD / 2).await;
        assert_eq!(runtime.invocations().in_flight, 0, "a loading guest holds no slot");
    };
    let (outcome, ()) = tokio::join!(delivered, check);
    outcome.expect("handled");
    let latest = epoch_millis(SystemTime::now() + GUEST_TIMEOUT);

    let reply = next(&mut stream).await;
    assert_eq!(reply.topic, "deadline.reply");
    let deadline = std::str::from_utf8(&reply.payload).expect("the deadline is text");
    let deadline: u64 = deadline.parse().expect("milliseconds since the epoch");
    assert!((earliest..=latest).contains(&deadline), "{deadline}");

    runtime.shutdown();
}

const STALLED_PACKAGE: &str = "test:stalled@1.0.0";

// a registry that records the one package it is asked for and never answers
struct SilentRegistry {
    asked: tokio::sync::mpsc::Sender<()>,
}

impl RegistrySource for SilentRegistry {
    fn acquire<'a>(
        &'a self, package: &'a str, endpoint: Option<&'a str>, grants: &'a Grants,
    ) -> BoxFuture<'a, Result<Vec<u8>, AcquireError>> {
        Box::pin(async move {
            assert_eq!(package, STALLED_PACKAGE);
            assert_eq!(endpoint, None, "a declared package names no registry of its own");
            assert_eq!(*grants, Grants::all());
            let _ = self.asked.try_send(());
            std::future::pending().await
        })
    }
}

// One place, and a registry that never answers. The delivery fails as
// unavailable within the package timeout, which is set low here, and a
// delivery on another topic — sent once the stall holds the place, to a guest
// already loaded — runs after it. Without the cap the first delivery never
// ends, so the test bounds its own wait.
#[tokio::test]
async fn stalled_load() {
    const LIMIT: Duration = Duration::from_millis(200);

    let (asked_tx, mut asked_rx) = tokio::sync::mpsc::channel(1);
    let done = Arc::new(AtomicBool::new(false));
    let ready = precompiled(test_programs::MESSAGING_HANDLE_ERR).expect("the guest precompiles");
    let runtime = Deployment::new()
        .entry(GuestEntry::package(STALLED_PACKAGE).route_messaging("stalled"))
        .entry(GuestEntry::new("ready", ready).route_messaging("ready"))
        .options(RuntimeOptions {
            messaging_max_in_flight: Some(1),
            package_timeout: LIMIT,
            ..RuntimeOptions::default()
        })
        .boot(Backends::defaults().await, |deployment| {
            deployment.registry_source(SilentRegistry { asked: asked_tx });
            deployment.host::<WasiMessaging>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = handler(&runtime);
    assert_eq!(handler.max_in_flight().get(), 1);

    let finished = Arc::clone(&done);
    let started = Instant::now();
    let stalled = async {
        let outcome = handler.handle(order("stalled")).await;
        finished.store(true, Ordering::SeqCst);
        (outcome, started.elapsed())
    };
    let ready = async {
        asked_rx.recv().await.expect("the stall was asked");
        let outcome = handler.handle(order("ready")).await;
        assert!(done.load(Ordering::SeqCst), "the loaded guest runs after the stall ends");
        outcome
    };
    let (stalled, ready) = Box::pin(tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(stalled, ready)
    }))
    .await
    .expect("the stall ends and the other topic runs");

    let (outcome, elapsed) = stalled;
    assert!(
        matches!(&outcome, Err(HandleError::Unavailable(reason)) if reason.contains("timed out")),
        "unexpected outcome: {outcome:?}"
    );
    assert!(elapsed < LIMIT + Duration::from_secs(1), "ended after {elapsed:?}");
    assert!(
        matches!(&ready, Err(HandleError::Released { reason, .. }) if reason.contains("ready")),
        "the loaded guest handles the other topic: {ready:?}"
    );

    runtime.shutdown();
}

fn epoch_millis(instant: SystemTime) -> u64 {
    let since_epoch = instant.duration_since(UNIX_EPOCH).expect("after the epoch");
    u64::try_from(since_epoch.as_millis()).expect("fits in u64 milliseconds")
}

// A topic no route matches has nothing to run: the message is dropped with `Ok`.
#[tokio::test]
async fn no_route() {
    let runtime = boot(&routed(), Backends::defaults().await).await;
    let handler = handler(&runtime);

    handler.handle(order("nowhere")).await.expect("an unrouted topic is dropped, not an error");

    runtime.shutdown();
}

// No guest loaded at boot exports the handler: a command-only guest, or a
// sole exporter declared from a path, which is never the catch-all.
#[tokio::test]
async fn inert() {
    let command = Deployment::new().guest("guest", test_programs::MESSAGING_REQUEST_REPLY);
    let declared =
        Deployment::new().entry(GuestEntry::new("guest", test_programs::MESSAGING_PRODUCE_HANDLE));

    for deployment in [command, declared] {
        let runtime = boot(&deployment, Backends::defaults().await).await;
        let handler = MessagingHandler::new(&runtime).expect("messaging routes consistent");
        assert!(handler.is_none(), "the messaging trigger is inert");
        runtime.shutdown();
    }
}

// Two exporters with no routes are ambiguous, and a route to a guest that
// does not export the handler is refused, both as the handler is built.
#[tokio::test]
async fn inconsistent_routes() {
    let ambiguous = Deployment::new()
        .guest("a", produce_handle())
        .guest("b", test_programs::MESSAGING_HANDLE_ERR);
    let command = std::fs::read(test_programs::MESSAGING_REQUEST_REPLY).expect("guest bytes");
    let misrouted =
        Deployment::new().entry(GuestEntry::new("guest", command).route_messaging("orders"));

    for (deployment, needle) in [(ambiguous, "2 capable guests"), (misrouted, "does not export")] {
        let runtime = boot(&deployment, Backends::defaults().await).await;
        let Err(error) = MessagingHandler::new(&runtime) else {
            panic!("routes refused for `{needle}` were accepted");
        };
        assert!(format!("{error:#}").contains(needle), "unexpected error: {error:#}");
        runtime.shutdown();
    }
}

// A routed guest that cannot be loaded never runs, and the outcome says so.
#[tokio::test]
async fn unloadable_guest() {
    let runtime = boot(&routed(), Backends::defaults().await).await;
    let handler = handler(&runtime);

    let error = handler.handle(order("absent")).await.expect_err("an unloadable guest is an error");
    assert!(
        matches!(&error, HandleError::Unavailable(reason) if reason.contains("absent")),
        "unexpected error: {error}"
    );

    runtime.shutdown();
}

// A consumer that returns is a server failure, not a clean exit: a backend
// that gives up on its transport must take the process down for a restart
// rather than leave it idle and looking healthy.
#[tokio::test]
async fn consumer_end() {
    let backends = Backends::defaults().await.messaging(EndedBroker);
    let runtime = boot(&sole(produce_handle()), backends).await;

    let error = WasiMessaging::run(&runtime).await.expect_err("an ended consumer fails the server");
    assert!(format!("{error:#}").contains("consumer ended"), "unexpected error: {error:#}");

    runtime.shutdown();
}

// The default broker's own delivery loop: every order published on the
// routed topic reaches the guest, which replies to each; the replies' own
// topic has no route, so they are dropped rather than fed back to the guest.
#[tokio::test]
async fn default_consume() {
    const ORDERS: usize = 8;

    let backends = Backends::defaults().await;
    let broker = backends.messaging.clone();
    let mut stream = broker.subscribe();
    // embedded bytes load at boot, so the orders do not race the guest's
    // first-use load
    let deployment = Deployment::new()
        .entry(GuestEntry::new("guest", produce_handle()).route_messaging("orders"));
    let runtime = boot(&deployment, backends).await;
    let consumer = tokio::spawn(broker.consume(Arc::new(handler(&runtime))));

    // each order is the message the guest's own command publishes
    for _ in 0..ORDERS {
        let mut order = order("orders");
        let mut metadata = Metadata::new();
        metadata.insert("content-type".to_owned(), "text/plain".to_owned());
        metadata.insert("key".to_owned(), "customer-1".to_owned());
        metadata.insert("tenant".to_owned(), "acme".to_owned());
        order.metadata = Some(metadata);
        order.reply = Some(Reply {
            topic: "orders.reply".to_owned(),
        });
        broker.send("orders".to_owned(), order).await.expect("published");
    }

    let mut replies = 0;
    while replies < ORDERS {
        let message = next(&mut stream).await;
        if message.topic == "orders.reply" {
            assert_eq!(message.payload, b"handled");
            replies += 1;
        }
    }

    consumer.abort();
    runtime.shutdown();
}

// The stop lands while the guest pauses over `slow`. Its reply still goes
// out, the request published after the stop is never read, and `run`
// returns once the delivery is done.
#[tokio::test]
async fn stop_in_flight() {
    let backends = Backends::defaults().await;
    let broker = backends.messaging.clone();
    let mut stream = broker.subscribe();
    let guest = std::fs::read(test_programs::MESSAGING_REPLYING).expect("guest bytes");
    let deployment =
        Deployment::new().entry(GuestEntry::new("guest", guest).route_messaging("slow"));
    let runtime = boot(&deployment, backends).await;
    let built = runtime.stores_built();

    let stop = async {
        let first = request("slow", b"first", Some("slow.reply"));
        broker.send("slow".to_owned(), first).await.expect("published");
        in_flight(&runtime).await;
        runtime.shutdown();
        let second = request("slow", b"second", Some("slow.reply"));
        broker.send("slow".to_owned(), second).await.expect("published");
    };
    let (outcome, ()) = tokio::join!(WasiMessaging::run(&runtime), stop);
    outcome.expect("a stopped server returns Ok");

    // the broker carried both requests, and the guest answered the first alone
    let mut carried = Vec::new();
    while let Ok(Some(message)) =
        tokio::time::timeout(Duration::from_millis(100), stream.next()).await
    {
        carried.push((message.topic, message.payload));
    }
    let expected = [("slow", "first"), ("slow", "second"), ("slow.reply", "first")]
        .map(|(topic, payload)| (topic.to_owned(), payload.as_bytes().to_vec()));
    assert_eq!(carried, expected);
    assert_eq!(runtime.stores_built(), built + 1);

    runtime.shutdown();
}

// resolves once an invocation holds a slot of the concurrency gate
async fn in_flight(runtime: &Runtime<Backends>) {
    let held = async {
        while runtime.invocations().in_flight == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), held).await.expect("an invocation takes a slot");
}

// passes each message it is handed to the test and never finishes with it
struct Stalled(mpsc::UnboundedSender<Message>);

impl Handler for Stalled {
    fn handle(&self, message: Message) -> BoxFuture<'static, Result<(), HandleError>> {
        self.0.send(message).expect("the test holds the receiver");
        future::pending().boxed()
    }

    fn max_in_flight(&self) -> NonZeroUsize {
        NonZeroUsize::new(2).expect("two is not zero")
    }

    fn stopped(&self) -> BoxFuture<'static, ()> {
        future::pending().boxed()
    }
}

// The transport stays open with a third order queued, which `dispatch` leaves
// unread while the handler holds the two it takes.
#[tokio::test]
async fn stalled_handler() {
    let (sender, mut handed) = mpsc::unbounded_channel();
    let orders = stream::iter((0..3).map(|_| order("orders"))).chain(stream::pending());
    let consumer = tokio::spawn(dispatch(Box::pin(orders), Arc::new(Stalled(sender))));

    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(5), handed.recv())
            .await
            .expect("an order reaches the handler")
            .expect("dispatch holds the handler");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), handed.recv()).await.is_err(),
        "a third order reached the handler"
    );

    consumer.abort();
}

#[tokio::test]
async fn messaging_request_reply() {
    let backends = Backends::defaults().await;
    let mut stream = backends.messaging.subscribe();

    // `backends` outlives the run so the broker stays open for the check
    // below; a closed broker ends the stream instead of staying quiet.
    run_guest(test_programs::MESSAGING_REQUEST_REPLY, backends.clone()).await;

    // Wire fidelity: the one request was published on its topic as the guest
    // sent it, and nothing else reached the broker.
    let request = next(&mut stream).await;
    assert_eq!(request.topic, "ping");
    assert_eq!(request.payload, b"ping");
    assert!(request.metadata.is_none(), "the request carried no metadata");
    assert!(
        tokio::time::timeout(Duration::from_millis(200), stream.next()).await.is_err(),
        "nothing else reached the broker"
    );
}

// fails every send with the kind its topic is named for, recording each
// topic so the run's exchanges are pinned
#[derive(Clone, Debug, Default)]
struct Faulting {
    sent: Arc<Mutex<Vec<String>>>,
}

impl MessagingClient for Faulting {
    fn endpoint(&self) -> FutureResult<Arc<dyn Endpoint>> {
        let endpoint = self.clone();
        async move { Ok(Arc::new(endpoint) as Arc<dyn Endpoint>) }.boxed()
    }
}

impl Endpoint for Faulting {
    fn consume(&self, _handler: Arc<dyn Handler>) -> FutureResult<()> {
        unreachable!("no test starts the trigger over this broker")
    }

    fn send(&self, topic: String, _message: Message) -> FutureResult<()> {
        self.sent.lock().expect("sent topics").push(topic.clone());
        let fault = match topic.as_str() {
            "not-found" => Error::NotFound("not found by the suite".to_owned()).into(),
            "denied" => Error::Denied("denied by the suite".to_owned()).into(),
            "invalid" => Error::Invalid("invalid in the suite".to_owned()).into(),
            "unsupported" => Error::Unsupported("unsupported by the suite".to_owned()).into(),
            "unavailable" => Error::Unavailable("unavailable in the suite".to_owned()).into(),
            _ => anyhow::anyhow!("an untyped backend failure"),
        };
        async move { Err(fault) }.boxed()
    }

    fn request(
        &self, _topic: String, _message: Message, _timeout: Option<Duration>,
    ) -> FutureResult<Message> {
        unreachable!("the host refuses the guest's one request")
    }
}

#[tokio::test]
async fn messaging_error_codes() {
    let backends = Backends::defaults().await.messaging(Faulting::default());

    let status = Deployment::new()
        .guest("guest", test_programs::MESSAGING_ERROR_CODES)
        .run_host::<WasiMessaging, _>(backends.clone())
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest failed");

    // the host refused every other call before it reached the broker
    let sent = backends.messaging.sent.lock().expect("sent topics").clone();
    assert_eq!(sent, ["not-found", "denied", "invalid", "unsupported", "unavailable", "other"]);
}

#[tokio::test]
async fn messaging_unstable() {
    run_guest(test_programs::MESSAGING_UNSTABLE, Backends::defaults().await).await;
}

// The SDK settles a handler's failure by its retry class, and the host hands
// the backend the settlement the guest returned. Of the host's error codes,
// only `invalid` and `unsupported` fail the same way when the call is made
// again, so only they reject.
#[tokio::test]
async fn messaging_outcomes() {
    let backends = Backends::defaults().await.messaging(Faulting::default());
    let runtime = boot(&sole(test_programs::MESSAGING_OUTCOMES), backends.clone()).await;
    let handler = handler(&runtime);

    let error = handler.handle(order("orders")).await.expect_err("an undecodable order fails");
    assert!(
        matches!(&error, HandleError::Rejected(reason) if reason.contains("undecodable")),
        "unexpected error: {error}"
    );
    let error = handler.handle(order("pricing")).await.expect_err("an unanswered upstream fails");
    assert!(
        matches!(&error, HandleError::Released { reason, delay: None } if reason.contains("pricing")),
        "unexpected error: {error}"
    );
    let error = handler.handle(order("ledger")).await.expect_err("a refused entry fails");
    assert!(
        matches!(&error, HandleError::Released { reason, delay: None } if reason.contains("ledger")),
        "unexpected error: {error}"
    );

    for (code, rejected) in [
        ("not-found", false),
        ("denied", false),
        ("invalid", true),
        ("unsupported", true),
        ("unavailable", false),
        ("other", false),
    ] {
        let error = handler.handle(order(code)).await.expect_err("a refused send fails");
        let reason = match &error {
            HandleError::Rejected(reason) if rejected => reason,
            HandleError::Released { reason, delay: None } if !rejected => reason,
            _ => panic!("`{code}` settled as {error}"),
        };
        assert!(reason.contains(code), "`{code}`: unexpected reason: {reason}");
    }

    // each relayed order reached the broker on its own topic, and nothing else did
    let sent = backends.messaging.sent.lock().expect("sent topics").clone();
    assert_eq!(sent, ["not-found", "denied", "invalid", "unsupported", "unavailable", "other"]);

    runtime.shutdown();
}

// A request route's reply reaches the delivery's reply topic through the
// default broker, and a delivery that awaits no reply drops it.
#[tokio::test]
async fn messaging_replying() {
    const QUOTE: &[u8] = br#"{"sku":"apple","quantity":3}"#;

    let backends = Backends::defaults().await;
    let mut stream = backends.messaging.subscribe();
    let runtime = boot(&sole(test_programs::MESSAGING_REPLYING), backends).await;
    let handler = handler(&runtime);

    handler.handle(request("quotes", QUOTE, Some("quotes.reply"))).await.expect("quoted");
    let reply = next(&mut stream).await;
    assert_eq!(reply.topic, "quotes.reply");
    assert_eq!(reply.payload, br#"{"sku":"apple","total_cents":375}"#);
    assert_eq!(metadata(&reply), [("content-type".to_owned(), "application/json".to_owned())]);

    handler.handle(request("echo", b"ping", Some("echo.reply"))).await.expect("echoed");
    let reply = next(&mut stream).await;
    assert_eq!(reply.topic, "echo.reply");
    assert_eq!(reply.payload, b"ping");
    assert_eq!(metadata(&reply), [("content-type".to_owned(), "text/plain".to_owned())]);

    handler.handle(request("quotes", QUOTE, None)).await.expect("quoted");
    assert!(
        tokio::time::timeout(Duration::from_millis(200), stream.next()).await.is_err(),
        "a reply no delivery awaits reached the broker"
    );

    runtime.shutdown();
}

fn request(topic: &str, payload: &[u8], reply: Option<&str>) -> Message {
    let mut message = Message::new(payload.to_vec());
    topic.clone_into(&mut message.topic);
    message.reply = reply.map(|topic| Reply {
        topic: topic.to_owned(),
    });
    message
}
