# HTTP Server Example

Demonstrates a basic HTTP server using `wasi-http` with GET and POST endpoints.

## Quick Start

```bash
make example http
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
# POST request
curl --header 'Content-Type: application/json' -d '{"text":"hello"}' http://localhost:8080

# GET request
curl http://localhost:8080
```
