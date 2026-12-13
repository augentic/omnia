# Examples

Most of Omnia's capabilities have a runnable example here; `omnia:vcs` and `omnia:plugins` have none yet. Each example is a **guest** (a WASI component compiled to `.wasm`, holding the application logic) plus a **runtime** (a native binary that loads the guest and provides its capabilities). The guests belong to the `example-guests` package ([`guests/Cargo.toml`](guests/Cargo.toml)) and the runtimes to the `examples` package ([`Cargo.toml`](Cargo.toml)), with both files of an example in its own directory.

## Quick start

From the repo root, build and run any single-guest example with:

```bash
make example http
```

Or use Cargo directly, for debugging. These are the two steps behind `make example <name>`: build the `<name>-wasm` guest, then run the `<name>` host against it.

```bash
cargo build -p example-guests --example http-wasm --target wasm32-wasip3
cargo run --example http -- -v run ./target/wasm32-wasip3/debug/examples/http_wasm.wasm
```

Guest artifact names use underscores: `http_wasm.wasm`, not `http-wasm.wasm`. Set any variable an example's README names in front of `cargo run`, as in front of `make example`. A command guest's arguments follow a second `--`, as in `cargo run --example cli -- run ./target/wasm32-wasip3/debug/examples/cli_wasm.wasm -- greet Ada`.

Servers are quiet by default: `-v` shows startup and readiness, `-vv` each request. `make example` passes `-v`. `RUST_LOG` targets a single crate on top (`RUST_LOG=omnia_wasi_http=trace`); see [Verbosity flags](../docs/reference/configuration.md#verbosity-flags).

Each example directory has a `README.md` with test commands and example-specific setup.

## Example index

### Getting started

| Example | Demonstrates |
| ------- | ------------ |
| [`http`](http) | Basic HTTP server: the raw WASI HTTP export, written out by hand, with Axum routing |
| [`keyvalue`](keyvalue) | Storing and retrieving state through `omnia:keyvalue` |
| [`cli`](cli) | A command guest, run once through the host's `run` grammar |

### One per capability

| Example | Demonstrates |
| ------- | ------------ |
| [`blobstore`](blobstore) | Object storage containers and blobs (`omnia:blobstore`) |
| [`config`](config) | Reading runtime configuration (`omnia:config`) |
| [`docstore`](docstore) | JSON documents with filters, sorting, and pagination (`omnia:docstore`) |
| [`identity`](identity) | OAuth token acquisition (`omnia:identity`) |
| [`messaging`](messaging) | Pub-sub, request-reply, and fan-out (`omnia:messaging`) |
| [`model`](model) | Model completion across the `omnia:model` boundary with the scripted test double |
| [`otel`](otel) | Guest OpenTelemetry instrumentation (`omnia:otel`) |
| [`sql`](sql) | CRUD over `omnia:sql` through the `Database` helpers, with schema setup on the `default` database |
| [`vault`](vault) | Secret storage (`omnia:vault`) |
| [`websocket`](websocket) | Real-time bidirectional messaging (`omnia:websocket`) |

### Composition and deployment patterns

| Example | Demonstrates |
| ------- | ------------ |
| [`http-outbound`](http-outbound) | Outbound HTTP from a guest, relayed or cached in an `omnia:keyvalue` bucket through `omnia_sdk::http::cache`, with mTLS client certificates |
| [`http-routing`](http-routing) | Two HTTP guests behind path prefixes via a deployment manifest |
| [`guest-link`](guest-link) | Host-mediated dispatch between two guests, with the manifest assembled in Rust |
| [`cli-static`](cli-static) | A compiled-in command deployment: inline guests, direct-command argv |

## Backends

All examples run against **in-memory** default backends. Two still reach outside the process: `identity` asks an OAuth server for a token, and `http-outbound` fetches from an origin. Data is process-local: keyvalue state is lost when the runtime stops, messages are delivered only within the process, SQL uses SQLite.

Swapping a default for a production backend (Redis, Kafka, Postgres, Azure, ...) is a one-line change in the runtime, with the guest untouched — see [Production Backends](../docs/guides/production-backends.md) for the wiring recipe:

```rust
omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiKeyValue: Redis,     // was: KeyValueDefault
    }
});
```

Demos that bind production backends or need external services live in the [`omnia-backends`](https://github.com/augentic/omnia-backends) repo. The [`cursor`](https://github.com/augentic/omnia-backends/tree/main/examples/cursor) demo's guest asks `omnia-cursor` for a live completion and answers the model's function-tool call. The [`otel`](https://github.com/augentic/omnia-backends/tree/main/examples/otel) demo sends guest spans and metrics through a collector to Jaeger and Prometheus. These need extra setup: credentials, CLI tools, containers, or network access.

For a complete application-scale service built on these patterns, see [`omnia-exemplar`](https://github.com/augentic/omnia-exemplar).
