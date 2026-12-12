# Vault Example

Demonstrates `wasi-vault` using the default (in-memory) implementation for secure secret storage.

## Quick Start

```bash
make example vault
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl --header 'Content-Type: application/json' -d '{"text":"hello"}' http://localhost:8080
```
