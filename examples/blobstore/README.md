# Blobstore Example

Demonstrates `omnia:blobstore`, through the `omnia_sdk::blobstore` bindings and
their `Container` helpers, using the default (in-memory) implementation.

## Quick Start

```bash
make example blobstore
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl --header 'Content-Type: application/json' -d '{"text":"hello"}' http://localhost:8080
```
