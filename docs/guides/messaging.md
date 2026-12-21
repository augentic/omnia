# Messaging

The `omnia:messaging` interface gives guests topic-based publish/subscribe, request-reply, and an inbound message trigger. The in-memory default (`MessagingDefault`, a broadcast channel) runs publish/subscribe and the trigger with zero infrastructure. Request-reply needs a broker that serves it, and the default does not (see [Request-reply](#request-reply)). Kafka (`omnia-kafka`) and NATS (`omnia-nats`) are drop-in production backends. The interface also declares `consumer`, `log`, and `admin` for batched consumption, ordered logs, and topic administration. All three are unstable. The SDK re-exports them raw as `messaging::consumer`, `log`, and `admin`, with no helpers, and every host answers `unsupported` for all three today.

The [`messaging`](../../examples/messaging/) example builds pub-sub, fan-out, and request-reply on one router, the patterns below.

> **Host prerequisite.** The runtime serving your guest must link this interface: add `WasiMessaging: MessagingDefault` (from `omnia_wasi_messaging`) to the `runtime!` `hosts:` map — see [Composing a Runtime](composing-a-runtime.md). Everything below is guest code.

## Publishing

Connect a client, build a `Message`, and send it to a topic. `messaging::default()` connects to the `default` broker, and `connect` takes a name:

```rust,noplayground
use omnia_sdk::messaging::{self, Message};

let client = messaging::default().await?;
let message = Message::json(&order)?.with_key(&order.customer_id).with_metadata("tenant", "acme");
client.send("orders.created", message).await?;
```

`Message::new(bytes)` builds a message from raw bytes, and `Message::json(&value)` serializes a value under the `application/json` content type. `with_key`, `with_content_type`, and `with_metadata` set the rest. The content type, key, and metadata travel with the message, and on Kafka the key also drives partition assignment. A backend carries every field given or fails with `unsupported`. A portable metadata name matches `[a-z][a-z0-9-]*`. A deployment declares one broker, `default`, and connecting to any other name fails with `not-found`.

## Handling incoming messages

Messaging is a **trigger**: the host (`WasiMessaging`) subscribes to topics and delivers each message to the guest's exported handler, instantiating a fresh guest instance per message:

```rust,noplayground
use omnia_sdk::{Handlers, Router, messaging};

async fn create_order(input: CreateOrder) -> Result<(), omnia_sdk::Error> {
    // ...
}

fn router() -> Router {
    Handlers::new().topic("orders.created", create_order).into_router()
}

messaging::export!(router);
```

A handler that reads the delivery's metadata takes a `Context` first, as `async fn(Context, I)`. A guest that writes the raw export implements `omnia_sdk::exports::messaging::incoming_handler::Guest`, binds it with `omnia_sdk::exports::messaging::export!`, which runs each delivery inside the guest telemetry scope, and dispatches through `omnia_sdk::messaging::handle` (see [Writing Guests](writing-guests.md#handling-incoming-messages)).

The guest router matches registered topics exactly; broker subscription patterns remain host configuration (`KAFKA_TOPICS`, `NATS_TOPICS`). `topic` decodes JSON and drops the handler's output. `Router::handle` answers a request route's reply, and reports a failure as an `omnia_sdk::Error`, whose code names it. A payload that does not decode is a `BadRequest` with the code `undecodable`. A delivery with no topic is a `BadRequest` with the code `missing-topic`, and one no route takes is a `NotFound` with the code `unhandled-topic`. A handler's failure takes its class and code from the first `omnia_sdk::Error`, binding error, or typed outcome such as `model::Exhausted` in its source chain, and anything else is a `ServerError`.

What the handler returns settles the delivery. `Ok` accepts it, and a failure crosses as a `Settle` carrying its code and description as the reason. Whether the failure `is_permanent()` decides which:

- A permanent failure rejects the delivery, as a message no redelivery handles. A bad request, a conflict, and an error with the code `invalid` or `unsupported` are permanent, whether a host call or the guest raised it. The backend drops or dead-letters the message.
- A transient failure releases it, as a failure that may pass. Any other failure is transient, a host call that failed with `not-found`, `denied`, `unavailable`, or `other` included. A backend that redelivers delivers the message again.

The router leaves a release's delay to the backend. A guest that sets one writes the raw export and returns the `Settle` itself.

The host sets the delivery's `deadline` to when it stops waiting, and the router hands it to the handler as `Metadata::deadline`. The host logs and counts a settlement, a trap, and a timeout alike. Kafka commits past a rejected record, and stops its consumer on a released one so the process restarts and replays the record (see the [`omnia-kafka` README](https://github.com/augentic/omnia-backends/tree/main/crates/kafka)). The in-memory default and NATS are finished with a failed message. In multi-guest deployments, each guest's `routes.messaging` patterns select it by NATS-style topic match — see [Multi-Guest Deployments](multi-guest-deployments.md#routing-inbound-traffic).

For non-JSON payloads, register the route with `topic_with(topic, handler, decode)` instead: the decoder `Fn(&Delivery) -> omnia_sdk::Result<I>` sees the whole delivery (payload, `key`, `content_type`, metadata, `reply_to`, and the broker's `attempt`, `position`, and `published_at` where it reports them) and refuses with an `omnia_sdk::Error`, usually `bad_request!`. Whatever it returns, the router reports a refusal as a `BadRequest` with the code `undecodable` and keeps its description, just as it does malformed JSON under `topic`.

## Request-reply

The requester sends and awaits one reply on the same call. A handler that answers registers with `request`, and the router sends its output as JSON to the address the delivery carried, through the `default` broker:

```rust
// Requester
let reply = client.request("quotes", message, None).await?;

// Handler
async fn quote(request: QuoteRequest) -> omnia_sdk::Result<Quote> {
    Ok(price(&request))
}

Handlers::new().request("quotes", quote)
```

The final `request` argument is an optional `Duration`; `None` defers to the backend's bound, and a zero timeout is `invalid`. A delivery's `reply_to` is `None` when the sender awaits no reply, and the handler then runs with nothing sent.

Request-reply is optional, and each backend answers a request in its own way:

- `MessagingDefault` fails it with `unsupported` and publishes nothing.
- `omnia-kafka` fails it with `unsupported` too.
- `omnia-nats` serves it. The request returns the first reply, or fails with `unavailable` when nothing answers in time.

To run request-reply, bind a backend that serves it (see [Production Backends](production-backends.md)).

`request_with(topic, handler, decode)` takes a decoder as `topic_with` does, and its handler returns the reply `Message`, for a reply with its own content type or key. A reply that does not encode is a `ServerError` with the code `invalid`, so it is permanent and rejects the delivery.

## Fan-out and async work

Handlers can publish further messages, including many at once. Join the sends to run them concurrently on one client. The first failed send then fails the handler, and the router settles the delivery by that failure's class:

```rust
let client = messaging::default().await?;
let sends = (0..1000).map(|i| client.send("downstream", make_message(i)));
futures::future::try_join_all(sends).await?;
```

A send handed to `wit_bindgen::spawn_local` runs apart from the handler instead. Unless the handler awaits the `JoinHandle` it returns, the send's failure reaches no one, and the delivery settles as handled whatever the send did.

A handler can also make outbound HTTP calls mid-message — capabilities compose freely inside one guest.

## Combining with HTTP

A single guest can export both the HTTP handler and the messaging handler — a common shape where REST endpoints enqueue work and the messaging handler processes it. The example's HTTP routes (`/pub-sub`, `/request-reply`) each drive one messaging pattern.

## Backends

| Backend | Notes |
| ------- | ----- |
| `MessagingDefault` (in-tree) | In-process broadcast; delivery only within the runtime process |
| `omnia-kafka` | Apache Kafka; `KAFKA_BROKERS`, `COMPONENT`, `KAFKA_TOPICS`, `KAFKA_CONSUMER_GROUP`, SASL via `KAFKA_USERNAME`/`KAFKA_PASSWORD`, optional Schema Registry (`KAFKA_REGISTRY_URL`) |
| `omnia-nats` | NATS core; `NATS_ADDR`, `NATS_TOPICS`, NKey auth via `NATS_JWT`/`NATS_SEED` |

Semantics to keep in mind when moving from the default to a broker: the in-memory backend is at-most-once within one process, while Kafka/NATS bring their own delivery, ordering, and consumer-group semantics. Guest code is unchanged, but handlers should be idempotent if the production broker can redeliver.

## WebSockets

The `omnia:websocket` interface is the same trigger shape pointed at WebSocket connections. The host (`WasiWebSocket`, default backend `WebSocketDefault`, a tungstenite server on `WEBSOCKET_ADDR`) accepts connections, names each with an opaque id, and delivers every message a peer sends to the guest's exported `incoming-handler`. Each message's route is the path its client connected on: the path's segments joined by dots, leaving out the query string and any empty segment, with each segment as the client sent it. A client at `/` sends a message with no route. A message is text or binary, and travels in a frame of that type. A guest connects a `Client` with `websocket::connect`, sends to the connections it names with `Client::send`, and reaches every open one with `Client::broadcast`. It receives through its `Router`: `Handlers::websocket` registers one handler for every event the deployment routes to the guest, and `omnia_sdk::websocket::export!` binds the router fn:

```rust,noplayground
use omnia_sdk::websocket::{self, Event, Message};
use omnia_sdk::{Handlers, Router};

omnia_sdk::websocket::export!(router);

fn router() -> Router {
    Handlers::new().websocket(echo).into_router()
}

// echo each message back to its sender
async fn echo(event: Event) -> omnia_sdk::Result<()> {
    let ws = websocket::default().await?;
    ws.send(&[&event.connection], event.message).await
}
```

The handler takes the whole `Event`, so it reads the sender's `connection` and the event's `route` there, and takes a `Context` first when it reads the event's metadata or `deadline`. The host sets each event's `deadline` to when it stops waiting. Each event runs inside the guest telemetry scope. A handler's error leaves the connection open, and the host logs it under its class: `websocket::handle` documents how an `omnia_sdk::Error` maps to one. A guest that handles every event itself implements `omnia_sdk::exports::websocket::incoming_handler::Guest` and binds it with `omnia_sdk::exports::websocket::export!`, which runs each event inside the same scope.

The [`websocket`](../../examples/websocket/) example relays each message a client sends to every other connected client with `Client::broadcast`. In manifests, `routes.websocket` entries use the same pattern syntax as messaging routes. A client at `/` reaches only a deployment without routes.
