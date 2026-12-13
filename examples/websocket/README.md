# WebSocket Server Example

Demonstrates `wasi-websocket` for real-time bidirectional communication: the guest relays each message a client sends to every other connected client.

## Quick Start

```bash
make example websocket
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

Connect two clients to the server on `WEBSOCKET_ADDR` (default `0.0.0.0:8081`) with any WebSocket client, such as [`websocat`](https://github.com/vi/websocat), one per terminal:

```bash
websocat ws://localhost:8081/
```

A line typed in one terminal appears in the other, and not in its own.
