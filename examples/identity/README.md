# Identity Example

Demonstrates `omnia:identity` using the default implementation, which asks an OAuth server for a token.

## Quick Start

Copy [`.env.example`](.env.example) to `.env` and fill in the OAuth client and token URL, then load it before running:

```bash
set -a && source examples/identity/.env && set +a
make example identity
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl http://localhost:8080
```
