# Configuration Reference

Omnia is configured entirely through environment variables (runtime options and backend connections) and an optional deployment manifest (guests, routes, mounts, the host variables guests see, the package store and registries). This page lists both.

## Runtime environment variables

The [guest limits](#guest-limits), [instance pooling](#instance-pooling), [concurrency gate](#concurrency-gate), and [memory layout](#memory-layout-and-artifacts-compile-affecting) variables are the fields of `RuntimeOptions`, as is [`HTTP_STREAM_TIMEOUT_MS`](#http-trigger). An embedder sets them in code with `DeploymentBuilder::options`, and the deployment then reads none of them from the environment. An embedder that keeps the operator's variables and overrides a few sets those fields on what `RuntimeOptions::load_env` returns.

### General

| Variable        | Default                                                    | Meaning                                                                                                                                          |
| --------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `RUST_LOG`      | unset (command `info`, server `warn`)                      | Log filter (e.g. `info`, `debug`, `omnia=trace`) for the whole process — the host console and every guest alike. The filter is decided once per run: its bare level is a verbosity flag (below), else this variable's, else the mode's default — `info` for a command, `warn` for a server — and this variable's targeted directives (`tower=off`, `omnia_core=trace`) always apply on top, so `RUST_LOG=my_sdk=debug omnia -v` runs at `debug,my_sdk=debug`. The console layer alone refines the runtime's own targets — `omnia::`, `omnia_core`, `omnia_link`, `omnia_plugin` — to the level a server run would give them: a flag's step from `warn`, else this variable's bare level as written, else `warn`; a directive here naming one of them (or `omnia`, a prefix of all four) stands as written. `omnia_link=debug` selects the in-process dispatch event (`omnia_link::polyfill`). Spans, exported events, and every guest follow the filter unrefined, so the `cli-run` span a guest's root spans join is live at a bare command run whether or not the console prints it. Metrics export whatever the filter is: the runtime's own, and any a backend or a guest records, including through a `tracing` event's `monotonic_counter.`, `counter.`, `histogram.`, or `gauge.` field. So a bare server run shows host warnings (an unrestricted guest beside a restricted one) and nothing else, and a bare command run the guests' progress and the runtime's warnings — a command deployment with no `wasi:cli/run` exporter warns that it is inert; `-v` adds the runtime's `info` — the `omnia ready` line, each guest's load with its digest, each `wasi:cli/run` exit, and the `cli-run:` span prefix on host lines inside the run — and `-vv` its decisions (initializing, instantiation, guest registration, the `wasi:cli/run` entry) at `debug`. Noisy dependencies (`hyper`, `h2`, `tower`, `tonic`, `opentelemetry`, `opentelemetry_sdk`, `omnia_wasi_otel`) are always muted, and a failed telemetry flush reports at `debug`. Every guest's WASI environment carries the decided filter as its `RUST_LOG` — and `NO_COLOR=1` when the console is not a terminal, so a guest's lines are as plain as the host's — beside the host variables the manifest's [`[env] inherit`](#deployment-manifest-omniatoml) names, and the process environment itself is never written. See [Verbosity flags](#verbosity-flags). |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset (no export)                            | OTLP gRPC endpoint for the host's traces and metrics and for the guest telemetry `OtelDefault` forwards, which share one channel — OpenTelemetry's own variable, with its per-signal `OTEL_EXPORTER_OTLP_{TRACES,METRICS}_ENDPOINT` taking precedence for their signal. A signal with no non-empty endpoint exports nothing, host or guest, instead of retrying against `localhost:4317` and stalling its exit on the flush. The choice is reported once at `debug`. Export is plain-text gRPC: an `https://` endpoint fails startup, as does a schemeless one unless `OTEL_EXPORTER_OTLP_INSECURE` is `true`. Guest telemetry is sent in the background in one attempt per batch, never retried, and a signal holds at most 16 MiB of it at once; an export past that fails with `unavailable`. Export errors never reach the console — the filter always mutes `opentelemetry` / `opentelemetry_sdk` / `tonic` / `tower`, and a failed guest export reports at `debug`. |
| `OTEL_EXPORTER_OTLP_HEADERS` | unset                                        | Headers every export carries, host and guest alike, as comma-separated `key=value` pairs with percent-encoded values (`tenant=acme,team=a%20b`). They travel unencrypted, since export carries no TLS, so keep secrets out of them. The per-signal `OTEL_EXPORTER_OTLP_{TRACES,METRICS}_HEADERS` replaces it for its signal, even when empty. A pair missing its key or value is dropped. |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | `10000`                                      | Milliseconds one export may take, host or guest. The per-signal `OTEL_EXPORTER_OTLP_{TRACES,METRICS}_TIMEOUT` takes precedence, and a value that is not whole milliseconds falls through to the next. The host's exporters retry within it, and the flush at the end of a run waits at most this long for a signal's queued guest telemetry. |
| `OTEL_EXPORTER_OTLP_INSECURE` | unset                                       | `true`, in any case, gives a schemeless endpoint (`collector:4317`) the `http://` scheme; otherwise it takes `https://`, which startup refuses. The per-signal `OTEL_EXPORTER_OTLP_{TRACES,METRICS}_INSECURE` takes precedence, and an endpoint's own scheme always stands. |
| `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` | `cumulative`          | OpenTelemetry's own variable, for host and guest metrics alike. `delta` or `lowmemory` sends counters and histograms as each interval's change, for a store that accepts only deltas. Up-down counters stay cumulative. |
| `OTEL_METRIC_EXPORT_INTERVAL` | `60000`                                     | Milliseconds between metric sends, host and guest alike: the host's own metrics, and the running totals of guest counters and histograms. The flush at the end of a run sends both as well. |
| `OTEL_RESOURCE_ATTRIBUTES` | unset                                          | OpenTelemetry's own variable: `key=value` pairs every export's resource carries, except `service.name`, which comes from the program name. `service.namespace` defaults to the program name and `service.version` to the omnia-core version; values set here replace those defaults, even when empty. A `service.instance.id` set here names the process. Otherwise `HOSTNAME` does, and without it the process takes a random id at startup, so no two processes share a series. |
| `OMNIA_MANIFEST` | unset                                                     | Path to the deployment manifest; the `--manifest` flag takes precedence.                                                                         |
| `COMPONENT`     | unset                                                      | Overrides the program name everywhere it appears — the OpenTelemetry service name, server logs, and the `omnia ready` line; defaults to the crate's package name under `runtime!`, or `omnia`. Read once at startup, never written back to the environment. |

Each guest invocation reports only what its counters and histograms recorded. `OtelDefault` adds those reports into running totals, one per series, and sends them every `OTEL_METRIC_EXPORT_INTERVAL`, so each series reaches the collector from one writer, the host process. They arrive as cumulative series, which Prometheus stores with no processor in front of it, or as deltas under `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta`. A metric keeps at most 2,000 attribute sets, and the rest are added into one series marked `otel.metric.overflow`. The totals hold at most 16 MiB, and an export that would start a series past that fails with `unavailable`. Gauges, up-down counters, and any running total a guest reports itself are sent as they arrive.

### Verbosity flags

`-v`/`--verbose` and `-q`/`--quiet` select the process tracing level relative to the mode's default: each `-v` is one step up the scale `off`, `error`, `warn`, `info`, `debug`, `trace`, each `-q` one step down, clamped at the ends. The flags repeat (`-vv`, `-qq`); `-v` beside `-q` is a usage error. On the host console the runtime's own targets step from a server's default `warn` whatever the mode, so a command's console carries its guests' progress at `info` and the runtime's from `-v`, as a server's does, and `-vvv` reaches the runtime's `trace` where the command's own level has clamped; the refinement is the console layer's, and spans, exported events, and every guest follow the run's level. A flag composes with whatever `RUST_LOG` the process carries, for the host console and every guest: it displaces the variable's bare level (`info`, `debug`, …) and leaves its targeted directives (`tower=off`, `my_sdk=debug`) in force, so `RUST_LOG=my_sdk=debug omnia -v` runs at `debug,my_sdk=debug` and `RUST_LOG=info omnia -v` at `debug`. No flag keeps the process variable as it stands and falls back to the mode's default only when the variable is unset (a variable that names only targets sets no bare level, as `EnvFilter` reads it), so any filter stays reachable as `RUST_LOG=<filter>` on a bare run. A token that is neither a level nor a directive is reported on stderr and dropped.

| Flags   | Command (default `info`) | Server (default `warn`) | Runtime's own targets, on the console (either mode) |
| ------- | ------------------------ | ----------------------- | -------------------------------------------------- |
| `-qqq`  | `off`                    | `off`                   | `off`                                              |
| `-qq`   | `error`                  | `off`                   | `off`                                              |
| `-q`    | `warn`                   | `error`                 | `error`                                            |
| *(none)* | `info`                  | `warn`                  | `warn`                                             |
| `-v`    | `debug`                  | `info`                  | `info`                                             |
| `-vv`   | `trace`                  | `debug`                 | `debug`                                            |
| `-vvv`  | `trace`                  | `trace`                 | `trace`                                            |

On the `run` grammar the flags are the host's, global to the command (`bin -v run …` and `bin run -v …` both parse); past `--` they belong to the command guest. On the direct-command path (a `runtime!` in `mode: command` with a compiled-in manifest) argv belongs to the command guest verbatim: the host reads `-v`, `-q`, `--verbose`, `--quiet`, and their repetitions (`-vv`) out of argv before `--` to decide the level, and removes nothing, so the guest declares the same flags in its own grammar — `omnia_sdk::command::Verbosity`, flattened — for its help and completions to list them and its parser to accept them. An embedder selects the level in code with `DeploymentBuilder::level`, and the runtime's own crates' with `DeploymentBuilder::runtime_level`.

### Guest limits

| Variable             | Default               | Meaning                                                               |
| -------------------- | --------------------- | --------------------------------------------------------------------- |
| `GUEST_TIMEOUT_MS`   | `30000`               | Wall-clock cap on a single server guest invocation and each link-dispatch hop on a server-rooted chain. A command-mode (`wasi:cli/run`) chain is uncapped, including its link hops. The HTTP, messaging, and WebSocket hosts count it from when an invocation takes its slot of the [concurrency gate](#concurrency-gate), so it bounds instantiation as well as the call. Each stamps the expiry it enforces on the invocation. An HTTP or messaging guest reads it as `Metadata::deadline`, and a WebSocket guest as its event's `deadline`. An HTTP guest's cap ends when its response head is sent. It does not bound the body that streams after the head, which [`HTTP_STREAM_TIMEOUT_MS`](#http-trigger) caps. |
| `PACKAGE_TIMEOUT_MS` | `30000`               | Wall-clock cap on getting a package, from the package store or a registry. It covers the whole of getting one, including a registry source an embedder supplies, and not the compile that follows. Past it, the load fails as `unavailable`. `0` is refused. |
| `MAX_MEMORY_BYTES`   | `268435456` (256 MiB) | Maximum linear memory a guest may grow to.                            |
| `PACKAGE_MAX_BYTES`  | `268435456` (256 MiB) | Largest response a package fetch reads. A larger one is refused as `invalid` while it streams, before it is kept. A registry the deployment routes to is capped on the package alone; one a load names is capped on every response. |
| `WASI_MAX_IO_SIZE`   | unset (64 KiB)        | Largest single file or socket read or write the host performs for a guest. A larger value moves a large file in fewer calls. |
| `MAX_FUEL`           | `0` (off)             | Per-invocation fuel budget; `0` disables metering. Compile-affecting. |
| `MAX_DISPATCH_DEPTH` | `8`                   | Maximum nesting depth for host-mediated calls between guests.         |
| `EPOCH_TICK_MS`      | `10`                  | Epoch-increment interval; the yield granularity for CPU-bound guests. `0` is refused. |
| `WASM_BACKTRACE`     | `false`               | Attach guest backtraces to trap errors.                               |
| `ASYNC_STACK_ZEROING` | `false`              | Zero async (fiber) stacks before reuse, so no data lingers between guest invocations that share a recycled stack; costs a wipe per reuse. |

### HTTP trigger

| Variable                 | Default        | Meaning                                                    |
| ------------------------ | -------------- | ---------------------------------------------------------- |
| `HTTP_ADDR`              | `0.0.0.0:8080` | Address the HTTP trigger's server listens on.              |
| `HTTP_HEALTH_PATH`       | unset (none)   | Path a probe requests, such as `/healthz`. The trigger answers it `200` without entering a guest. It is matched exactly and answered before the request's `Host` is checked, so it wins over a guest route that covers it, and a path below it goes to the guest. A request path starts with `/` and holds no `?`, `#`, or whitespace, and startup refuses any other value. See [Readiness and health](../guides/deployment.md#readiness-and-health). |
| `HTTP_STREAM_TIMEOUT_MS` | unset (no cap) | Wall-clock cap on an HTTP response body, counted from when its head is sent. A body still streaming at the cap is cut, and the client sees it fail rather than end. Unset, a body streams for as long as the guest writes it. `0` is refused. |
| `HTTP_HEADER_TIMEOUT_MS` | `30000`        | Time a new connection has to send its first request's head, over HTTP/1.1 or HTTP/2. A connection still without one is closed. `0` is refused. |
| `HTTP_IDLE_TIMEOUT_MS`   | `75000`        | Time a connection may go with no request in flight after its first. A connection quiet for that long is closed. Keep it above the idle timeout of any proxy in front. `0` is refused. |
| `HTTP_SEND_TIMEOUT_MS`   | `30000`        | Time a response may wait on a client that has stopped reading. Past it, the connection is closed with a warning, which ends the guest and frees its slot of the [concurrency gate](#concurrency-gate). Time the guest takes to write is not counted. `0` is refused. |
| `HTTP_MAX_CONNECTIONS`   | unset (twice the gate's slots) | Most connections the server holds at once. At the cap, a new connection waits to be accepted until an open one closes, for instance at `HTTP_IDLE_TIMEOUT_MS`. Keep it below the descriptors the process may hold (`ulimit -n`), which guests' outgoing connections and files share. `0` is refused. |

`HTTP_ADDR`, `HTTP_HEALTH_PATH`, `HTTP_HEADER_TIMEOUT_MS`, `HTTP_IDLE_TIMEOUT_MS`, `HTTP_SEND_TIMEOUT_MS`, and `HTTP_MAX_CONNECTIONS` are the fields of `omnia_wasi_http::ServerOptions`. The trigger's server reads them from the environment alone, while an in-process caller passes them to `HttpHandler::with_options`. `HttpHandler::serve` serves a listener its caller has bound, so it reads no `HTTP_ADDR`.

### Instance pooling

The pooling allocator recycles instance slots so per-request instantiation stays cheap. The table below lists the commonly tuned variables; the **complete** list (including the long tail of wasmtime mirrors) lives in `crates/core/src/options.rs`, where every field carries a doc comment naming its variable and default.

| Variable                     | Default                     | Meaning                                                       |
| ---------------------------- | --------------------------- | ------------------------------------------------------------- |
| `POOLING`                    | `true`                      | Enable the pooling instance allocator.                        |
| `POOL_MAX_INSTANCES`         | `1000`                      | Maximum component instances held by the pool. `0` is refused while pooling is on. |
| `POOL_MAX_MEMORY_BYTES`      | inherits `MAX_MEMORY_BYTES` | Linear-memory size reserved per pooled memory.                |
| `POOL_MAX_UNUSED_WARM_SLOTS` | `100`                       | Unused warm slots retained for fast reuse.                    |
| `POOL_METRICS_INTERVAL_MS`   | `5000`                      | Interval between occupancy samples of the pool and the [concurrency gate](#concurrency-gate); `0` disables. |
| `POOL_IDLE_RELEASE_MS`       | `0`                         | Idle time, from the last guest invocation, after which warm slots' resident memory is released to the OS; `0` disables. |

The pool's totals follow `POOL_MAX_INSTANCES` unless set:

| Variable                    | Default                                                                              |
| --------------------------- | ------------------------------------------------------------------------------------ |
| `POOL_TOTAL_CORE_INSTANCES` | 4 × `POOL_MAX_INSTANCES`                                                             |
| `POOL_TOTAL_TABLES`         | 4 × `POOL_MAX_INSTANCES`, plus the decommit margin                                   |
| `POOL_TOTAL_MEMORIES`       | `POOL_MAX_INSTANCES`, plus the decommit margin                                       |
| `POOL_TOTAL_STACKS`         | 2 × `POOL_MAX_INSTANCES`, plus the decommit margin while `ASYNC_STACK_ZEROING` is on |

These fit a guest built from one module, as an `omnia-sdk` guest is. It takes three core instances, one memory, and two tables. It runs on one stack, and takes a second while it blocks in a call and the host completes another of its calls. A component composed from several modules takes more of each, so a deployment that runs one sets the `POOL_TOTAL_*` totals it needs.

The decommit margin covers the freed slots wasmtime holds back from reuse while it [batches their resets](../guides/performance-tuning.md#3-batched-decommit). wasmtime keeps one queue of freed slots for each core, up to 16, and each queue holds back up to `POOL_DECOMMIT_BATCH_SIZE` − 1 of them, so the margin is min(cores, 16) × (`POOL_DECOMMIT_BATCH_SIZE` − 1). It is 0 at the default batch of 1. A stack is held back only while `ASYNC_STACK_ZEROING` is on. A set `POOL_TOTAL_*` is used as is, so a deployment that sets one and raises the batch adds the margin itself.

Further tunables mirror wasmtime's pooling configuration one-to-one: `POOL_MEMORY_KEEP_RESIDENT`, `POOL_TABLE_KEEP_RESIDENT`, `POOL_ASYNC_STACK_KEEP_RESIDENT`, `POOL_DECOMMIT_BATCH_SIZE`, `POOL_PAGEMAP_SCAN`, and per-component/per-module limits. See `crates/core/src/options.rs` for the authoritative list with doc comments.

### Concurrency gate

| Variable                     | Default              | Meaning                                                            |
| ---------------------------- | -------------------- | ------------------------------------------------------------------ |
| `MAX_CONCURRENT_INVOCATIONS` | `POOL_MAX_INSTANCES` | Most invocations the triggers, the command driver, and calls through `Runtime::dispatcher` run at once. `0` is refused, and so is a value above `POOL_MAX_INSTANCES` while pooling is on. |
| `MESSAGING_MAX_IN_FLIGHT`    | half the gate, rounded up | Most message deliveries that load their guest, wait for a slot, or hold one at once. `0` is refused, and so is a value above the gate. |

Each invocation a trigger runs holds one slot of the gate, from before its guest is instantiated until its instance is back in the pool. That includes a trigger an embedder runs itself, since `Runtime::lease` and `Runtime::try_lease` take the slot. A guest loads before its invocation takes one, so a guest's first load holds no slot. A command's run holds one for as long as it runs, and a call an embedder makes through `Runtime::dispatcher` holds one until its callee's instance is back in the pool. When every slot is held:

- HTTP answers `503` with `Retry-After: 1`. A probe of [`HTTP_HEALTH_PATH`](#http-trigger) takes no slot, so it still answers `200`.
- A WebSocket event fails before its guest is instantiated. It is lost: nothing goes back to the peer, and nothing redelivers it. Each built-in WebSocket connection holds at most one slot; many connections can still fill the gate.
- A message delivery waits for a slot, and its guest timeout counts from when it takes one. No more than `MESSAGING_MAX_IN_FLIGHT` deliveries load their guest, wait for a slot, or hold one at once. One past them waits its turn off the gate, so HTTP and WebSocket keep the rest of it.
- A command's run waits for a slot.
- A call through `Runtime::dispatcher` waits for a slot.

An invocation the gate admits can still find the pool full. Calls between guests take instances outside the gate, and a set `POOL_TOTAL_*` may leave no room for the freed slots a batched decommit holds back. HTTP answers such a request `503` with `Retry-After: 1` as well, logs the cause at `warn`, and counts it on `processing_errors`, not on `invocations_refused`. A WebSocket event and a message delivery fail as they do whenever their guest cannot be instantiated.

A call from one guest to another takes no slot, since the invocation at the root of its chain holds one. It still takes an instance from the pool. A deployment whose guests call other guests, including guests they load through `omnia:plugins/loader`, sets the gate below `POOL_MAX_INSTANCES` to leave those instances room. [Pool sizing](../guides/performance-tuning.md#2-pool-sizing) gives the formula. While the variable is unset and pooling is on, the first call between guests logs a warning.

With `POOLING=false` there is no pool, and the gate is the only bound on how many invocations run at once. `POOL_METRICS_INTERVAL_MS` samples the gate as well as the pool, with pooling on or off.

### Memory layout and artifacts (compile-affecting)

`MAX_FUEL`, `MEMORY_RESERVATION`, `MEMORY_GUARD_SIZE`, and `BRANCH_HINTING` affect compilation and must be identical when a component is pre-compiled (`compile`) and later run. Together with the two artifact options below they are the runtime's `CompileOptions` (`RuntimeOptions::compile_options()`), the value the compiler takes explicitly: `CompileOptions::default()` is these defaults, so an artifact compiled with it loads into a runtime whose environment sets none of them. `MEMORY_RESERVATION_FOR_GROWTH` is a runtime-only setting.

Two further compile-affecting options trade artifact size against introspection: `DEBUG_SYMBOLS` (default `false`) emits ELF symbol tables in compiled artifacts for profilers and `wasmtime objdump`, and `GENERATE_ADDRESS_MAP` (default `true`) records the machine-code-to-wasm-offset map that gives traps and backtraces their wasm offsets. Set `DEBUG_SYMBOLS=true` when profiling; set `GENERATE_ADDRESS_MAP=false` for the smallest artifacts if you can live without wasm offsets in trap messages.

### Default backends

| Variable                                                             | Default                  | Used by                                                     |
| -------------------------------------------------------------------- | ------------------------ | ----------------------------------------------------------- |
| `HTTP_CONNECT_TIMEOUT`                                               | `10` (seconds)           | `HttpDefault` outbound client. `0` is refused.              |
| `HTTP_FIRST_BYTE_TIMEOUT_MS`                                         | `10000` (milliseconds)   | `HttpDefault`: added to the connect timeout to give the total wait for the reply head, counted from the start of the send (20 seconds with both defaults). Past it, the request fails with `connection-read-timeout`. A request's own `first-byte-timeout` overrides it. `0` and a combined deadline outside the clock's range are refused. |
| `HTTP_BETWEEN_BYTES_TIMEOUT_MS`                                      | `60000` (milliseconds)   | `HttpDefault`: how long an outbound reply's body may go without a byte. Past it, the body fails with `connection-read-timeout`. A request's own `between-bytes-timeout` overrides it. `0` and a deadline outside the clock's range are refused. |
| `HTTP_BODY_BUFFER_CHUNKS`                                            | `1`                      | `HttpDefault`: body chunks a guest may write ahead of the network, on the responses it serves and the requests it sends |
| `WEBSOCKET_ADDR`                                                     | `0.0.0.0:8081`           | `WebSocketDefault` server: the address it listens on when the WebSocket trigger starts |
| `WEBSOCKET_MAX_CONNECTIONS`                                          | `1024`                   | `WebSocketDefault` server: the most connections it holds, counted from accept. A connection past it is closed without a reply. `0` is refused. |
| `WEBSOCKET_MAX_MESSAGE_BYTES`                                        | `1048576`                | `WebSocketDefault` server: the largest message, and frame, a client may send. A larger one closes its connection with 1009. `0` is refused. |
| `CONFIG_KEYS`                                                        | unset (serves none)      | `ConfigDefault`: the host variables served, comma-separated |
| `KEYVALUE_BUCKETS`                                                   | `default`                | `KeyValueDefault`: the buckets served, comma-separated      |
| `DOCSTORE_COLLECTIONS`                                               | `default`                | `DocStoreDefault`: the collections served, comma-separated  |
| `SQL_DATABASE`                                                       | shared in-memory SQLite  | `SqlDefault`: the database `default`                        |
| `SQL_DATABASES`                                                      | unset                    | `SqlDefault`: the further databases served, comma-separated |
| `SQL_DATABASE__<NAME>`                                               | private in-memory SQLite | `SqlDefault`: the listed database `<name>`                  |
| `IDENTITY_CLIENT_ID`, `IDENTITY_CLIENT_SECRET`, `IDENTITY_TOKEN_URL` | unset                    | `IdentityDefault` OAuth flow for the identity `default`. A malformed `IDENTITY_TOKEN_URL` fails startup. |
| `IDENTITY_REQUEST_TIMEOUT_MS`                                        | `10000` (milliseconds)   | `IdentityDefault`: the longest one token request may take. `0` is refused. |
| `IDENTITY_NAMES`                                                     | `default`                | `IdentityStub`: the identities served, comma-separated      |
| `VAULT_LOCKERS`                                                      | `default`                | `VaultDefault`: the lockers served, comma-separated         |

A guest names a bucket, collection, database, identity, or locker other than `default` only when the deployment declares it, and the default backends refuse any other name.

`ConfigDefault` reads the variables `CONFIG_KEYS` names once, when it connects. Each entry takes the grammar and matching of [`env.inherit`](#deployment-manifest-omniatoml), so `ORDERS_*` serves every variable it prefixes and `*` alone serves them all. A guest's `get` for any other key answers unset. The first such read of a variable the host does set logs a warning naming the variable, so a key the deployment forgot to serve shows in the log rather than as a silent default. A runtime can compile its keys in instead, as `WasiConfig: ConfigDefault(ConnectOptions { keys: vec![..] })`, and then never reads `CONFIG_KEYS`.

Production backend variables (Redis, Kafka, Azure, ...) are listed in [Production Backends](../guides/production-backends.md#configuration) and each backend crate's README.

## Deployment manifest (`omnia.toml`)

Selected by `--manifest <path>` or `OMNIA_MANIFEST`, or compiled in as a default via the `runtime!` macro's `manifest:` field or inline manifest keys (see [Composing a Runtime](../guides/composing-a-runtime.md#default-manifest-manifest)). The manifest requires at least one `[[guest]]`. Each guest must state its source and grants. All relative paths resolve against the manifest's directory.

The same schema is constructible programmatically as an `omnia::Manifest` value (`Manifest::new()` with the fluent `guest`/`mounts`/`inherit`/`store`/`registries`/`plugin_grants` setters, or `Manifest::from_wasm(path)?` for the one-guest shorthand, which reads the component now so it loads at boot; routes and grants are set on each `GuestEntry` with its `route_http`/`route_messaging`/`route_websocket` and `grants` builders) and passed to `DeploymentBuilder::new().manifest(...)` — see [Multi-Guest Deployments](../guides/multi-guest-deployments.md#programmatic-manifests). Either way, the invariants (at least one guest, every guest named, unique names, well-formed `inherit` entries, well-formed grants, in-process transport) are validated when the deployment is built.

```toml
# --- Guests (required, repeatable) -----------------------------------
[[guest]]
name = "router"                     # the guest's identity; never parsed by the runtime
source.path = "./router.wasm"       # .wasm or pre-compiled .bin
routes.http = ["/api"]              # inbound routes targeting this guest;
routes.websocket = ["events.*"]     # one optional list per trigger

[guest.grants]                      # required unless the guest sets grants = "all"
env = ["ORDERS_*"]                  # of what [env] inherit passes
mounts = [{ name = ".", writable = true }]  # ask to write the workspace
hosts = ["api.example.com:443"]     # the hosts it calls out to, here on one port
guests = ["responder"]              # the guests it calls or loads
interfaces = [                      # the packages it imports code from
    "wasi:cli", "wasi:clocks", "wasi:random", "omnia:otel",  # what every omnia-sdk guest imports
    "wasi:filesystem",              # to use its mount
    "wasi:http",                    # to serve `/api` and call its hosts
    "acme:orders",                  # a package it calls `responder` through
]

[[guest]]
source.path = "./responder.wasm"    # named by the file's stem: `responder`
routes.messaging = ["events.build.>"]
command = true                      # command-mode target (at most one guest)
grants = "all"

[[guest]]
name = "tool"                       # loaded when a guest first `load`s "tool"
source.path = "./tool.bin"          # `omnia compile` output loads from a path
digest = "sha256:…"                 # only under a pin; raw .wasm needs none
grants = "all"

[[guest]]
source.package = "acme:adapter@1.2.0"   # from the [plugins] store, else fetched through
                                    # its registries, at first use; named `acme:adapter`
grants = "all"

# --- Mounts (optional, repeatable) ------------------------------------
[[mount]]
name = "."                          # guest-visible preopen name
path = "../workspace"
writable = true                     # omit for read-only (default)

# --- Env (optional) ---------------------------------------------------
[env]
inherit = ["ORDERS_*", "TZ"]        # host variables every guest sees; `*` passes all

# --- Plugins (optional) -----------------------------------------------
[plugins]
store = "~/.app/store"              # where every package is kept; `~/` is $HOME
registries.path = "./wasm-pkg.toml" # wasm-pkg client configuration routing a fetch
paths = []                         # exact read-only mount names allowed for path loads

[plugins.grants]                    # optional: a guest loaded by path or release reaches
interfaces = [                      # only what is listed, within its loader's grants
    "wasi:cli", "wasi:clocks", "wasi:random", "omnia:otel",
]

# --- Transport (optional) ----------------------------------------------
[transport]
default = "in-process"              # in-memory routing; the only implemented kind
```

When a guest loads: a guest compiled into the runtime — a `runtime!` invocation's embedded `path:`, the component `run <component>` names, a programmatic `GuestEntry::new(name, bytes)` — loads at boot. Every other guest, which is every `[[guest]]` in a manifest file, loads at its first use: the first time a route, the command drive, a link call, a host dispatch, or a guest's `loader.load(declared("name"))` names it. Nothing marks the difference; the source kind is the rule. Boot still validates everything the manifest states (names, routes, mounts, grants, the store and its registries), but a missing file, a pin miss, a refused artifact, or an import the guest's grants do not reach surfaces when the guest is first named, not at startup.

Field notes:

- **`guest.name`** — the guest's identity (`GuestId`), opaque to the runtime core; routing, link dispatch, and a guest's `loader.load(declared("name"))` refer to it. Omitted, the `source.path` file's stem names the guest (`./guests/echo.wasm` is `echo`), and a `source.package` reference without its version names that guest (`acme:adapter@1.2.0` is `acme:adapter`); give a name when the file is not called what callers dispatch to, two files share a stem, or two versions of one package are declared. Names are unique. The retired `id` key is an unknown key.
- **`guest.source`** — `source.path` is a local component relative to the manifest: raw `.wasm`, or `omnia compile` output when the entry pins its `digest` (unpinned, a pre-compiled file is refused at first use, since it is read while guests run). `source.package` is an exact `namespace:name@version` acquired at first use — from the `[plugins]` store when it holds the release, fetched through `[plugins] registries` and written to the store once otherwise — and admits raw `.wasm` alone. A `runtime!` invocation's inline guest embeds its component instead (`path:` — see the [macro reference](runtime-macro.md#guest-entries-pathpackage-name-routes-command-digest-grants)), and embedded bytes load at boot in either format.
- **`guest.digest`** — the `sha256:<hex>` the source's bytes must hash to, checked before wasmtime sees them. For `omnia compile` output from a `source.path` the pin is what admits it; for raw wasm it is a pin like any other — advised for every path whose file could change between boot and first use, in particular one under a directory the deployment also mounts `writable`. A `declared` load takes no digest of its own; the entry's pin is the one that holds.
- **What guests call between themselves** needs no declaration. Each component says what it imports and exports; every interface outside `wasi:`, `omnia:`, and the packages linked hosts declare (`Host::packages`) is relayed by the host to whichever guest exports it, including a guest registered after startup or a declared guest the call is the first use of. An import no guest exports is relayed too, so the deployment boots and the call fails. A guest under grants calls only the guests its `guests` list names. A runtime built without the `link` feature leaves such imports unsatisfied. A `services` key is an unknown key.
- **`guest.command`** — marks the guest command mode drives (its `wasi:cli/run`); at most one guest may carry it. Without a mark, the sole `wasi:cli/run` exporter among the guests loaded at boot is the catch-all — several unmarked exporters fail the run as ambiguous, and a first-use guest is never the catch-all, so a manifest file's command guest carries the mark.
- **`guest.grants`** — required on each declared guest. Use `[guest.grants]` to list what the guest reaches, or `grants = "all"` to grant everything the deployment makes available. An omitted list in a table grants nothing, `interfaces` included. Startup refuses a guest that states neither form. `run <component>` still creates an unrestricted guest.
  - `env` — the host variables the guest sees through `wasi:cli/environment`, of those [`env.inherit`](#deployment-manifest-omniatoml) passes. Each entry must reach a variable `inherit` passes. The runtime's `RUST_LOG` and `NO_COLOR` reach the guest whatever the list says. What it reads through `omnia:config` is held by `interfaces` instead, and served from the variables [`CONFIG_KEYS`](#default-backends) names.
  - `mounts` — the `[[mount]]`s preopened into the guest. Each entry must match a declared mount. A name such as `"src"` grants read-only access, as does `{ name = "src" }`. Set `writable = true` in a matching entry to ask for write access. For example, `["*", { name = "out", writable = true }]` reaches every mount but asks to write only `out`, regardless of entry order. If the deployment makes `out` read-only, startup still succeeds and writes fail.

    The same access applies to the guest's preopens, `omnia:vcs` and the workspaces it lends a model. A path the guest loads through `omnia:plugins` must lie beneath a mount it reaches, or the load is `denied`. So must each local address an `omnia:vcs` `clone`, `fetch`, or `push` dials, beneath a writable one for a `push`, or the call is `denied` before anything runs.
  - `hosts` — the hosts the guest reaches out to. The list holds:
    - each outbound `wasi:http` request, and each redirect `HttpDefault` follows, which fail with `http-request-denied` before anything connects;
    - a model worker's `egress`, whose every entry must lie within the list, or the completion is `denied`;
    - the `registry` an `omnia:plugins` `release` load names, and each request and redirect of its fetch, which are `denied` before anything connects;
    - each address an `omnia:vcs` `clone`, `fetch`, or `push` dials, and each redirect its backend follows, which are `denied` before anything connects.

    An entry is a host name (`api.example.com`), `*.suffix` for a domain and every host beneath it, or `*` for every host name. A host name or `*.suffix` may end in a colon and a decimal port from 1 to 65535, written without leading zeros, as in `api.internal:8443`. The wildcard `*` alone takes no port. A name carries no scheme or path, is not an IP literal, and does not end in a numeric label (`2130706433`, `example.1`), which reads as an IP address. Matching ignores case. An entry without a port allows every port on the names it matches. An entry with a port allows only that port. No list, even `*`, matches an address or a name ending in `.`.

    Each HTTP request and redirect must match both the name and the destination port. A URL without a port uses 80 for HTTP or 443 for HTTPS. A guest loaded by path or release gets only the destinations both grants allow. For example, `*.example.com:443` combined with `api.example.com` allows only `api.example.com:443`. [Security Model](../security-model.md#what-omnia-does-not-protect-against) says what a granted name can still lead to.
  - `guests` — the guests the guest calls or loads, by name. The list holds:
    - each link call, which fails before its target loads, naming the caller and the target;
    - each `omnia:plugins` load, which is `denied` before anything is read or fetched. A load is held by the name it registers under: the declared name, a path's file stem, or a release's reference without its version.
  - `interfaces` — the packages the guest imports code from (`wasi:http`, `acme:orders`). Admission refuses a component that imports a function or resource from any other package, naming every such package in one error. An import of types alone needs no entry. Every guest built on `omnia-sdk` imports `wasi:cli`, `wasi:clocks`, `wasi:random`, and `omnia:otel`. A guest that uses its mounts adds `wasi:filesystem`, and one that serves HTTP adds `wasi:http`, which lets it call its `hosts` as well. Name each package rather than writing `wasi:*`: a prefix reaches every package it starts, so `wasi:*` grants `wasi:http`, and with it outbound requests to its `hosts`, to a guest that serves no HTTP, and `wasi:sockets`, which is linked but refuses every address.

  An `env`, `mounts`, `guests`, or `interfaces` entry is a whole name, or a prefix that ends in `*`. An `interfaces` entry names a package (`wasi:http`), never an interface or a version. Startup refuses an entry of the wrong shape, naming it. Grants hold what a guest imports. What it exports, and who calls it, they leave alone.
- **`mount`** — a host directory, read-only unless marked writable. An unrestricted guest gets every mount with the deployment's access. A guest with a grants table must name the mount to read it and ask for write access to write it. Its path is canonicalised and its directory opened once at startup, and every guest's preopen is that open directory. A mount at or beneath a writable mount's directory is refused at startup. A writable mount may sit inside a read-only mount unless the read-only mount supplies code through `plugins.paths`. CLI `--mount` entries layer on top; a duplicate guest-visible name wins over the manifest, before any directory opens.
- **`plugins.paths`** — the exact names of read-only mounts from which the guest loader may load components by path. For example, `paths = ["code"]` under `[plugins]` allows loads through the mount named `code` when the loading guest reaches it. Omitted or empty, no path load is allowed. The loader selects the most specific mount the guest reaches, with `.` as the fallback. If that mount isn't listed, it denies the request before reading the file and does not try another mount. Startup refuses an unknown or writable name and any writable mount that shares or lies inside a listed mount's directory. This setting does not affect declared guests or release loads.
- **`env.inherit`** — the host variables every guest sees, each a whole name or a prefix that ends in `*` (`ORDERS_*`); `*` alone passes every variable. A guest sees no other host variable: its environment is these, read once at startup, plus `RUST_LOG` (the run's filter) and `NO_COLOR=1` when the console is plain. A guest that declares grants sees only those of these its `env` grant names. A name is `[A-Za-z_][A-Za-z0-9_]*`, and startup refuses any other entry. A host variable named outside that grammar, such as Windows' `ProgramFiles(x86)`, is reached by a prefix (`ProgramFiles*`) alone. Matching is case-sensitive, against the name as the host spells it, so `PATH` does not pass a Windows host's `Path`. CLI `--env` entries add to the list. What a guest reads through `omnia:config` is served apart from this list: `ConfigDefault` serves the variables [`CONFIG_KEYS`](#default-backends) names, whatever the list names.
- **`[plugins]`** — where packages come from, for a `source.package` guest at its first use and a package a loading guest names itself, and what a guest loaded at run time reaches. `store` is the directory every package is kept in, flat, one file per release named `namespace_name@version.wasm` (`acme:adapter@1.2.0` is `acme_adapter@1.2.0.wasm`); a leading `~/` expands against `$HOME` when the deployment builds (unset, startup fails), and any other relative path resolves against the manifest. A release the store holds is served from it with no network and no registry consulted, whoever wrote it — `wkg get acme:adapter@1.2.0 -o <store>/` or a plain `cp` stage a release by hand — so a stored release is final until its file is removed, and removing it is the refresh. The store may not lie beneath a writable mount, present or not, since a guest could then write what the deployment loads; it is refused at startup. `registries` is the [wasm-pkg client configuration](https://github.com/bytecodealliance/wasm-pkg-tools) (`default_registry`, `namespace_registries`, `package_registry_overrides`, per-registry `[registry."..."]` backend settings) a release the store lacks is fetched through, as a `path` relative to the manifest, and the fetched bytes are verified against the registry's digest and written to the store once. A package resolves to its package override, else its namespace's registry, else `default_registry`; a package routed nowhere is refused, naming its namespace and the store file that would have served it, before any registry is dialled. The same routing governs a package a loading guest names itself: the registry such a load may name serves only a namespace the configuration routes nowhere, and what it serves is admitted for that load and never written to the store; a package the configuration routes is fetched from its registry alone. The file is read and parsed when the deployment builds, so a missing or malformed one fails startup, not the first use. `grants` is a table shaped as `guest.grants` is: what a guest loaded by `path` or `release` reaches, within the grants of the guest that loaded it, checked against the deployment at startup as a guest's are. Omitted, such a guest runs under its loader's grants, and startup logs that. A guest a `declared` load names keeps its own entry's grants. A runtime built without the `loader` feature refuses a manifest carrying `[plugins]` or a `source.package` guest at startup; a manifest without `[plugins]` refuses every package guest's first use, typed. The retired top-level `[registries]` table is an unknown key.
- **`guest.routes`** — inbound routes targeting the declaring guest, one list per trigger: `http` prefixes (longest prefix wins), `messaging` topics and `websocket` routes (NATS-style: `*` one token, `>` the rest; a message's route is the path its client connected on, [WebSockets](../guides/messaging.md#websockets)). Route tables are aggregated across guests at load; a route may name a first-use guest, which loads on the first event that matches. If a trigger has no routes and exactly one guest loaded at boot exports its handler, that guest is the catch-all — a first-use guest never is, so a manifest file's guest is reached by its routes, its `command` mark, a link call, or its name, or it never runs. CLI routes are not yet parsed; a sole `wasi:cli/run` exporter receives command-mode invocations.
- **`transport`** — `in-process` (the default) is in-memory routing of lifted values to a fresh callee task. `unix`, `nats`, and `quic` are reserved for distributed dispatch and rejected at load today.
