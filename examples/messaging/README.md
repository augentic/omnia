# Messaging Example

Demonstrates `omnia:messaging` on one `omnia_sdk` router, which the guest binds as both its HTTP and its messaging export:

- `POST /pub-sub` publishes the JSON body to topic `a`.
- Topic `a` fans out: each delivery publishes 1000 keyed messages to topic `b`.
- `POST /request-reply` sends the body to topic `c` as a request, and topic `c`'s handler answers through the router.

The host runs the default (in-memory) messaging backend. See [Messaging](../../docs/guides/messaging.md) for what each backend answers a request.

## Quick Start

```bash
make example messaging
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl --header 'Content-Type: application/json' -d '{"text":"hello"}' http://localhost:8080/pub-sub
curl -d 'hello' http://localhost:8080/request-reply
```
