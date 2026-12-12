# WebSocket Server Example

Demonstrates `wasi-websocket` for real-time bidirectional communication.

## Quick Start

```bash
make example websocket
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl --header 'Content-Type: application/json' -d '{"text":"hello"}' http://localhost:8080
```
