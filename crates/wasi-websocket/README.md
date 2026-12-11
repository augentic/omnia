# Omnia WASI WebSocket

This crate provides the WebSocket interface for the Omnia runtime.

## Interface

Implements `omnia:websocket`, the interface the SDK's `websocket` module binds,
over one `Endpoint` per backend.

- A guest connects to a WebSocket service by name. The deployment declares
  one, `default`, and any other name fails with `not-found`.
- Each event names the connection that sent it by an id the backend mints.
  The id is opaque, and no other connection ever gets it.
- A message is text or binary, and travels in a frame of that type. Every
  backend carries a portable message and close frame, and may reject any
  other with `invalid`.
- `connections` sends to the connections a guest names, closes one, and
  asks whether one is open. A send skips a connection that is not open,
  and closing one succeeds. A close code no endpoint may send is `invalid`, and so is a
  reason over 123 bytes.
- `broadcast` is optional, and sends to every open connection except those
  the guest names.
- A receiving guest exports `incoming-handler`. The host routes each event
  to a guest, and sets its `deadline` to when it stops waiting. An error leaves the connection open.
- The host answers `unsupported` for what a backend's `Endpoint` does not
  serve yet:
  - `close` and `exists`;
  - a `broadcast` that leaves out a connection.
- An event carries no backend metadata yet.

## Backend

- **Default**: A `tokio-tungstenite` server that external clients connect to. It serves every call, and mints each connection a random id. Each message's route is the path its client connected on: the path's segments joined by dots, leaving out the query string and any empty segment, with each segment as the client sent it. A client at `/` reaches only a deployment without routes.
  - It listens on `WEBSOCKET_ADDR` (default `0.0.0.0:8081`) when the trigger starts, whether or not a guest takes events, and a failed listen fails the trigger. Once the runtime stops, it accepts no more connections, and open ones stay until the process exits.
  - A connection has 10 seconds to finish its handshake.
  - It holds at most `WEBSOCKET_MAX_CONNECTIONS` connections (default 1024), counted from accept. It closes one past the cap without a reply.
  - A message or frame over `WEBSOCKET_MAX_MESSAGE_BYTES` (default 1048576) closes its connection with status 1009.
  - It reads the next message on a connection only after the trigger finishes handling the previous one, even if no route matched or the gate refused it. Messages on one connection finish in order. A ping or close frame behind a slow message waits too. Other connections can still make progress.
  - If you read `Endpoint::events` directly, call `Endpoint::handled(&event)` once after processing each event, or pass the event to `WebSocketHandler::handle`, which acknowledges it for you. The server waits for each subscribed reader. With no readers, it keeps reading immediately.
  - A wrapper that filters events must acknowledge the ones it discards. To transform an event for the trigger, modify the received event or a clone rather than constructing a new `Event`; this preserves the acknowledgement for that delivery.

## Usage

Add this crate to your `Cargo.toml` and use it in your runtime configuration:

```rust,ignore
use omnia_wasi_websocket::{WasiWebSocket, WebSocketDefault};

omnia::runtime!({
    hosts: {
        WasiWebSocket: WebSocketDefault,
    }
});
```

## License

MIT OR Apache-2.0
