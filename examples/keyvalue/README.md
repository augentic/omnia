# Key-Value Example

Demonstrates `omnia:keyvalue` using the default (in-memory) implementation.

The guest opens a bucket named `omnia_bucket`. The in-memory backend serves
only the buckets `KEYVALUE_BUCKETS` declares (`default` when unset), so the
host runs with that bucket declared.

## Quick Start

```bash
KEYVALUE_BUCKETS=omnia_bucket make example keyvalue
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
curl --header 'Content-Type: application/json' -d '{"text":"hello"}' http://localhost:8080
```
