# Config Example

Demonstrates listing runtime configuration over `omnia:config`.

The runtime serves the host variables `HOME` and `USER`, the keys it
compiles into `ConfigDefault`. A runtime that compiles none in serves the
variables `CONFIG_KEYS` names, and none when it is unset.

## Quick Start

```bash
make example config
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl http://localhost:8080
```
