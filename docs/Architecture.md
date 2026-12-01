# Architecture

This document explains how Omnia is put together: the layering, the core abstractions, and the execution flow from CLI to guest invocation. It is background reading — for hands-on material, start with [Getting Started](getting-started.md) and the [how-to guides](README.md#how-to-guides).

For shared terminology (**runtime core**, **host-injected tools**, **Law 2**, and when "floor" means something else), see the [Glossary](glossary.md).

## Overview

Omnia is a thin, opinionated wrapper around [wasmtime](https://github.com/bytecodealliance/wasmtime) for running WASI components. It lets WebAssembly guests interact with external services (databases, message queues, models, and so on) through standardized WASI interfaces, while hosts swap backend implementations without changing guest code.

```text
┌─────────────────────────────────────────────────────────────────────┐
│                           Host Runtime                              │
│                                                                     │
│  ┌────────────┐  ┌────────────┐  ┌────────────┐  ┌────────────┐     │
│  │  Backend   │  │  Backend   │  │  Backend   │  │  Backend   │     │
│  │  (Redis)   │  │  (Kafka)   │  │  (genai)   │  │ (in-memory)│     │
│  └─────┬──────┘  └─────┬──────┘  └─────┬──────┘  └─────┬──────┘     │
│        │               │               │               │            │
│  ┌─────┴──────┐  ┌─────┴──────┐  ┌─────┴──────┐  ┌─────┴──────┐     │
│  │ wasi-kv    │  │ wasi-msg   │  │ wasi-model │  │ wasi-blob  │     │
│  │ (WASI API) │  │ (WASI API) │  │ (WASI API) │  │ (WASI API) │     │
│  └─────┬──────┘  └─────┬──────┘  └─────┬──────┘  └─────┬──────┘     │
│        │               │               │               │            │
│        └───────────────┴───────┬───────┴───────────────┘            │
│                                │                                    │
│                         ┌──────┴──────┐                             │
│                         │    omnia    │                             │
│                         │ (wasmtime)  │                             │
│                         └──────┬──────┘                             │
│                                │                                    │
│   ┌────────────────────────────┴─────────────────────────────────┐  │
│   │                    WebAssembly Guests                        │  │
│   │        (Your application logic — one or many .wasm)          │  │
│   └──────────────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────────┘
```

## Core Concepts

### Guest/Host Architecture

Omnia follows the WebAssembly Component Model's guest/host pattern:

- **Guest**: Application code compiled to WebAssembly (`.wasm`), targeting `wasm32-wasip3` (WASI 0.3). The guest is portable and backend-agnostic.
- **Host**: The native runtime that loads and executes guests. It provides concrete implementations of WASI interfaces by connecting to actual backends.

This separation allows the same guest to run with different backends — swap the in-memory key-value store for Redis without changing application logic.

### Three-Layer Architecture

```text
┌─────────────────────────────────────────────────────────────────┐
│  Layer 3: Backends                                              │
│  Concrete connections to external services                      │
│  In-tree defaults (KeyValueDefault, SqlDefault, ...) and the    │
│  production crates in omnia-backends (redis, kafka, ...)         │
├─────────────────────────────────────────────────────────────────┤
│  Layer 2: WASI Interfaces (crates/wasi-*)                       │
│  Abstract service capabilities defined by WIT interfaces        │
│  Examples: wasi-keyvalue, wasi-messaging, wasi-model            │
├─────────────────────────────────────────────────────────────────┤
│  Layer 1: Composition root + live-runtime SDK                   │
│  omnia — assembly, lifecycle, optional-crate composition        │
│  omnia-core — wasmtime engine, registry, dispatch, traits       │
│  omnia-link — guest-to-guest dispatch (omnia `link` feature)    │
│  capability crates (omnia-plugin, …) target omnia-core          │
└─────────────────────────────────────────────────────────────────┘
```

Layers 1 and 2 form the **runtime core** — domain-agnostic infrastructure that routes opaque identities and satisfies typed effects. Within Layer 1, `omnia` is the composition root and `omnia-core` is the live-runtime SDK a capability crate targets. Which backend serves an interface is deployment configuration the core never parses (the glossary's **Law 2**).

## Crate Organization

### Composition root (`omnia`) and live-runtime SDK (`omnia-core`)

`omnia` is the composition root: it owns deployment assembly, process lifecycle, and composition of the optional crates. Embedders depend on it alone (`omnia::…` paths). A deployment's `Cargo.toml` never names `omnia-core`, `omnia-link`, `omnia-plugin`, or `omnia-cli`, and neither does any path the `runtime!` macro emits (it imports even its `Result` as `omnia::anyhow::Result`). Re-exports are `#[doc(inline)]` so the rendered documentation shows `omnia::…` paths too.

`omnia` provides:

- **Deployment pipeline**: `DeploymentBuilder` builds a `Deployment` from a `Manifest` (loaded from `omnia.toml`, synthesized from a single `.wasm`, or constructed programmatically)
- **Lifecycle**: `Wiring`, `ConnectAll`, `Mode`; `run` / `run_with` take a built `Deployment`, call `Deployment::assemble`, then drive command mode or the trigger servers
- **Optional-crate composition**: `omnia-link` (guest-to-guest dispatch — every interface a guest imports outside the runtime's own `wasi:`/`omnia:` namespaces is relayed to the guest exporting it — behind the `link` feature; without it such an import fails at boot), `omnia-plugin` (the guest loader, `omnia:plugins/loader`, behind the `loader` feature; `Deployment::assemble` links its host and hands the runtime the registry client its `source.package` guests are acquired with — the `plugins.store` package store first, the `registries` routing after; a deployment declaring `plugins` or a package guest requires it; a loaded guest is raw wasm, or `omnia compile` output where the source admits it, and compiling the former needs `jit`), and the `runtime!` macro. `link` and `loader` are independent: compiled-in guests may call each other; loaded guests may be host-only.

`omnia-core` is the live-runtime SDK a capability crate targets. Depend on it directly only when building another capability crate. It provides:

- **Runtime handle**: `Runtime<B>` over `StoreCtx<B>`, which `Deployment::assemble` builds; `Registry` holds pre-instantiated guests beside the declared sources not yet loaded, and `Runtime::guest` is the one seam every use resolves through — a declared guest loads there on its first use
- **Core traits**: `Host`, `Connect`; `Backends`, the shape of the bundle every runtime type is generic over; `HostCtx`, `Provides`, and the `HostView` a host over one client reaches its backend through, the seam between a host and the bundle that serves it, joined by `StoreCtx::view` (see [Extending Omnia](#extending-omnia))
- **Link seam**: the `LinkSeam` trait and `NoLinks` no-op the registry drives; guest→guest linking itself lives in `omnia-link` (`InProcessLinks`)
- **Dispatch**: `Dispatcher`, a named-target call on a fresh instance of the target; a host binding calls through it, and so does every guest→guest link call
- **Telemetry**: `Telemetry`, the host's `tracing` subscriber — console logging with the OTLP span and metric exporters beneath it — `telemetry::{flush, resource}` over the providers it publishes, and `telemetry::{forward_traces, forward_metrics}`, which queue guest telemetry for the exporters' collector over their channel
- **Admission seam**: `Runtime::admit_bytes` under a `Policy` (`Declared` for the deployment's own entries, `CallerNamed` for bytes a caller names) is the one body every admitter passes — the first-use seam `Runtime::guest`, `Runtime::register`, and the loader — so a declared name is bound by its entry alone wherever bytes arrive, and every guest is seated under the `Grants` its entry or its caller names; `Runtime::acquire` fetches a package through the `RegistrySource` trait, which lives here; `Extensions` is where `omnia-plugin` installs the loader's grant, the runtime's mounts as path roots and the grants a guest loaded by path or package runs under

`omnia-cli` is a leaf grammar crate: clap plus argv-precedence over paths and strings, with no `omnia-*` dependencies. `omnia` materializes a `RunPlan` into a `Manifest` and drives the runtime, and compiles a `CompilePlan` with `omnia::compile`. `omnia-compile` is a leaf over wasmtime alone: `CompileOptions`, the compile-affecting settings `omnia-core` applies to the runtime's engine so a pre-compiled artifact loads, and `compile`, the ahead-of-time compiler behind its `cranelift` feature, which omnia's `jit` feature forwards to and `omnia::compile` re-exports. A build pipeline that pre-compiles a guest depends on `omnia-compile` and links the compiler without the runtime.

Key traits:

```rust
/// The shape of a deployment's backend bundle, implemented for every type
/// with it; the one bound `Runtime<B>`, `Host<B>`, and `Wiring<B>` put on `B`.
pub trait Backends: Clone + Send + Sync + 'static {}

/// Implemented by every WASI host over the deployment's backend bundle `B`:
/// `add_to_linker` links its functions into the shared linker, and `run` is
/// a no-op default that trigger servers (HTTP, messaging, WebSocket)
/// override with their serve loop.
pub trait Host<B: Backends>: Sync + Send {
    fn add_to_linker(linker: &mut Linker<StoreCtx<B>>) -> Result<()>;
    fn run(runtime: &Runtime<B>) -> impl Future<Output = Result<()>> + Send;
}

/// Implemented by backends for connection management.
pub trait Connect: Sized + Sync + Send {
    type ConnectOptions: FromEnv;
    fn connect() -> impl Future<Output = Result<Self>>;   // from environment
    fn connect_with(options: Self::ConnectOptions) -> impl Future<Output = Result<Self>>;
}
```

### WASI Interface Crates (`crates/wasi-*`)

Each interface crate is host-only: it provides a host implementation and, with one exception, a default backend. Its guest bindings live in `omnia-sdk`:

| Crate            | Interface         | Purpose                            | Default backend                           |
| ---------------- | ----------------- | ---------------------------------- | ----------------------------------------- |
| `wasi-http`      | `wasi:http`       | HTTP client/server (trigger)       | `HttpDefault` — hyper client, axum server |
| `wasi-keyvalue`  | `omnia:keyvalue`  | Key-value storage                  | `KeyValueDefault` — in-memory             |
| `wasi-messaging` | `omnia:messaging` | Pub/sub messaging (trigger)        | `MessagingDefault` — in-process broadcast |
| `wasi-blobstore` | `omnia:blobstore` | Blob storage                       | `BlobStoreDefault` — in-memory            |
| `wasi-sql`       | `omnia:sql`       | Parameterized SQL and transactions | `SqlDefault` — SQLite                     |
| `wasi-docstore`  | `omnia:docstore`  | JSON document store with filters   | `DocStoreDefault` — in-memory             |
| `wasi-config`    | `omnia:config`    | Runtime configuration              | `ConfigDefault` — the variables `CONFIG_KEYS` names |
| `wasi-vault`     | `omnia:vault`     | Secrets management                 | `VaultDefault` — in-memory                |
| `wasi-identity`  | `omnia:identity`  | Identity/OAuth tokens              | `IdentityDefault` — OAuth2 client flow    |
| `wasi-otel`      | `omnia:otel`      | Guest OpenTelemetry export         | `OtelDefault` — the host's collector      |
| `wasi-websocket` | `omnia:websocket` | WebSocket connections (trigger)    | `WebSocketDefault` — tungstenite server   |
| `wasi-model`     | `omnia:model`     | Model completions with grants      | `ModelDefault` — deterministic echo       |
| `wasi-vcs`       | `omnia:vcs`       | Version control over lent mounts   | none — `omnia-git` in `omnia-backends`    |

Each crate's `wit/` directory holds the [WIT](https://component-model.bytecodealliance.org/design/wit.html) interface definitions, with a copy of each package they use under `wit/deps/` that `mise run wit-sync` keeps in step with its owner. Every `omnia:*` package is also published to the `omnia.host` wasm-pkg registry, as the [WIT Packages](reference/wit-packages.md) reference describes.

### Guest SDK (`crates/sdk`, `crates/guest-macros`)

`omnia-sdk` defines the transport-neutral `Handler`, `Context`, `Handlers`, and `Router` at its crate root, and one adapter per transport in that transport's module: the axum-backed HTTP router in `http` (behind the default `http` feature), the exact-topic messaging router in `messaging`, and the command façade in `command` (`parse` → `Command::call` → `Response`, with `command::export!` binding the `wasi:cli/run` export; clap-backed parts behind the `command` feature). Each transport's `export!` binds its WASI export over the guest's router fn. A guest that writes a raw export calls the matching adapter instead, and `exports` holds the messaging and WebSocket `incoming-handler` traits it implements. Failures share one vocabulary across transports: an `Error`'s `ErrorKind` maps to an HTTP status and to an exit code (1 to 5; clap usage errors exit 64), and both HTTP and the command line emit the same `ErrorBody` discriminant. Every transport carrier (`x-request-id` headers, messaging metadata, `Metadata::from_env`) mints a request id from the platform's CSPRNG when none arrives, and the router's dispatch runs the handler in a span carrying it. The HTTP and messaging hosts stamp each invocation's deadline, the instant `GUEST_TIMEOUT_MS` expires, as the `x-deadline` header and the delivery's `deadline`, so a handler reads its budget as `Metadata::deadline`. `omnia-sdk` also carries the guest bindings for every `omnia:*` interface, generated by `wit-bindgen` from the interface crates' WIT and committed under `crates/sdk/src/bindings` (`mise run bindgen` regenerates them, and CI fails when they drift). One module per interface (`blobstore`, `config`, `docstore`, `http`, `identity`, `keyvalue`, `messaging`, `model`, `otel`, `plugins`, `sql`, `vault`, `vcs`, and `websocket`) opens its resource through one `open` or `connect` (and `default()` where the interface has a default binding), re-exports the types a guest holds at its root with typed helpers as their methods, and keeps the generated bindings public beneath it, next to the MCP server module (`mcp::McpServer`, `mcp::router`) and the outbound response cache `http::cache` (behind the `http` feature). A binding fails with the shared `types::Error`, which `?` converts into an `omnia_sdk::Error` coded as the class of failure, and a typed outcome of `model`, `plugins`, or `vcs` converts under the outcome's name. `guest-macros` provides the `#[instrument]` tracing attribute and the `Settings` and `FromRow` derives, which `omnia-sdk` re-exports.

### Host macro (`crates/host-macros`)

Provides the `runtime!` macro, re-exported as `omnia::runtime!`:

```rust
omnia::runtime!({
    mode: server,            // or `command`; server is the default
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiKeyValue: Redis,
    }
});
```

The macro generates a `Backends` bundle (one connected backend per `Host: Backend` pair, with one uniform `omnia::Provides` impl per row handing each backend to `StoreCtx::view`), a `Wiring` implementation whose `link` runs on the `Deployment` before `assemble` and whose `serve` runs every host (capability hosts resolve immediately through `Host::run`'s no-op default; trigger servers loop until shutdown), and a `main` that delegates to `omnia::main`. The runtime itself is always the library type `omnia::Runtime<Backends>` over `omnia::StoreCtx<Backends>` — the macro emits wiring, not a runtime.

## The Guest Registry

A deployment can hold many guests. All of them share one wasmtime `Engine` and one `Linker`; the `Registry` maps each opaque `GuestId` to a pre-instantiated `InstancePre`, so per-request instantiation is cheap, and keeps beside that table the `Source` of every declared guest not yet loaded — a manifest file's `[[guest]]`, a `package:` — which `Runtime::guest` loads the first time anything names it. Four things hang off the registry:

- **Route tables** — per-trigger routing (each guest's `routes.http` by longest prefix, `routes.messaging`/`routes.websocket` by NATS-style pattern) selects which guest handles an inbound request.
- **Grants** — each guest's `Grants` sit beside its `InstancePre`, and admission refuses a component that imports code from a package outside its `interfaces`. Each store the runtime builds for a guest holds only the inherited variables its `env` names and preopens only the mounts its `mounts` name; a guest without grants shares the runtime's own sets. The link relay and the guest loader hold each call and load a guest makes to the guests its `guests` name, before the target loads.
- **Mounts** — `[[mount]]` entries preopen host directories into every guest sandbox its grants reach (read-only unless marked writable). `MountRegistry::open` canonicalises and opens each directory once, and every store's `wasi:filesystem/preopens` serves those handles, never reopening a path. A mount at or beneath a writable mount's directory is refused at startup. A read-only mount is also a root the guest loader reads a component from when a guest names a path beneath it; a writable mount never is, and one overlapping a read-only mount's directory is refused at startup.
- **Link seam** — every import a guest makes outside the runtime's own namespaces (`wasi:`, `omnia:`; the predicate is `omnia::is_host`, and it is closed — a native host linked under any other namespace collides with the polyfill at boot, so a third-party host lives under `omnia:` or the predicate grows) is polyfilled onto the shared linker, nothing declaring it; a call goes to the guest its leading string argument names, through the calling store's `Dispatcher`, which runs the export of the same name, matched exactly, on a fresh callee instance on its own task, with nesting bounded by `MAX_DISPATCH_DEPTH`; the callee inherits the caller's chain context — its depth and its wall-clock policy. A call racing a deregister may complete against the departing guest, exactly as an in-flight invocation does. The registry always holds a `LinkSeam`: `InProcessLinks` (in `omnia-link`) under omnia's `link` feature, `NoLinks` (every method a no-op) without it.

All of this is declared in the `omnia.toml` manifest ([reference](reference/configuration.md#deployment-manifest-omniatoml)) or assembled programmatically with the `omnia::Manifest` fluent API; a bare `.wasm` path on the command line remains the zero-config single-guest case.

## Runtime Execution Flow

1. **CLI parsing** — the generated `main` delegates to `omnia::main`, which parses the standard grammar. A `compile` compiles its component under the environment's compile-affecting settings and exits. A `run` (`omnia-cli` decides the source over `--manifest` / `OMNIA_MANIFEST` / positional `<wasm>` / compiled-in) materializes a `Manifest` and appends CLI `--mount` and `--env` entries onto it.
2. **Build** — `DeploymentBuilder` validates the manifest, expands `~/` paths against `$HOME`, resolves mounts, refuses a package store beneath a writable mount, reads the `registries` configuration, loads the guests compiled into the runtime (embedded bytes, the `run <component>` file — raw wasm or `omnia compile` output, either loads), carries every other `[[guest]]` as a declared `Source`, and returns a `Deployment` ready for host linking.
3. **Assemble** — `run` connects backends, `Wiring::link` adds each host to the linker, `Deployment::assemble` links the guest loader host (with the `loader` feature), builds the `Runtime` with the registry client `source.package` guests are acquired through — over the `plugins.store` store and the `registries` routing, unless `Deployment::registry_source` selected one. Assembling the registry starts the epoch ticker, a thread that advances the engine's epoch so a guest that never pauses still yields and still meets its timeout. It runs until the engine drops.
4. **Bootstrap** — starts pool-metric sampling, then logs **`omnia ready`**.
5. **Drive** — command mode invokes the guest's `wasi:cli/run` once and exits with its status; server mode awaits every trigger server.
6. **Request handling** (server mode) — trigger hosts (`WasiHttp`, `WasiMessaging`, `WasiWebSocket`) accept requests, route to a guest, resolve it through `Runtime::guest` (a declared guest loads here on its first request), instantiate it in a fresh store, and return the response.

```text
CLI → Build → assemble → bootstrap → drive
                                       ├─ command mode → wasi:cli/run → ExitStatus
                                       └─ server mode  → trigger servers → per-request instantiate
```

### Isolation and pooling

Every invocation gets a **fresh instance in its own store** — no state survives between requests, and guests cannot observe each other except through host-mediated dispatch. To keep this cheap, the pooling instance allocator (on by default, `POOLING=true`) recycles instance slots; guest resource ceilings (`GUEST_TIMEOUT_MS` for server/dispatch, `MAX_MEMORY_BYTES`, `MAX_FUEL`) bound each invocation. See [Configuration](reference/configuration.md) for the tunables.

## Configuration

All backends and runtime options use environment variables, read through omnia's `FromEnv` derive. Each field names its variable, and a load fails once, naming every variable that is unset or does not parse:

```rust
use omnia::FromEnv;

#[derive(Debug, Clone, FromEnv)]
#[env(crate = omnia)]
pub struct ConnectOptions {
    #[env(from = "REDIS_URL", default = "redis://localhost:6379")]
    pub url: String,
    #[env(from = "KEYVALUE_BUCKETS", default = "default", with = omnia::env::list)]
    pub buckets: Vec<String>,
}
```

The derive emits:

- `FromEnv`, which `Connect::connect()` calls;
- `with_env`, which applies the variables an operator sets over options built in code;
- `load_from`, which loads through a lookup in place of the environment;
- `Default`, where every field has a `default` or is an `Option`.

The consolidated list is in [Configuration](reference/configuration.md); individual backend READMEs document service-specific variables.

## Directory Structure

```text
omnia/
├── crates/
│   ├── omnia/                  # Composition root (assembly, lifecycle, optional crates, runtime!)
│   ├── core/                   # Live-runtime SDK (engine, registry, dispatch, stores, subscriber)
│   ├── link/                   # Guest-to-guest dispatch (InProcessLinks; installed by omnia behind `link`)
│   ├── sdk/                    # Guest SDK (Handler/Context/Handlers, HTTP/messaging/command adapters, errors, capabilities, MCP, the generated bindings)
│   ├── guest-macros/           # #[instrument], #[derive(Settings)], #[derive(FromRow)]
│   ├── host-macros/            # runtime!, #[derive(HostCtx)], #[derive(FromEnv)]
│   ├── plugin/                 # Plugins capability (loader host + acquisition; re-exported by omnia)
│   ├── cli/                    # Leaf `run`/`compile` grammar (parsed by omnia's generated `main`)
│   ├── compile/                # Ahead-of-time guest compiler (the compile-affecting settings and the artifact the runtime deserializes)
│   ├── test/                   # Test doubles, runtime harness, and wasm fixture pipeline
│   ├── test-programs/          # Guest scenario programs driven by the e2e test suites
│   └── wasi-*/                 # WASI interface implementations
│       ├── src/
│       │   ├── lib.rs          # bindgen!, the <Name>Client trait, the Wasi<Name> host
│       │   ├── *_impl.rs       # Host*WithStore impls on Wasi<Name>, one file per WIT interface
│       │   └── default_impl.rs # <Name>Default, the in-tree backend
│       └── wit/                # WIT interface definitions
├── examples/                   # One guest + runtime pair per capability
│   └── <example>/
│       ├── guest.rs            # Guest code (→ .wasm)
│       └── runtime.rs          # Host code (→ native binary)
├── xtask/                      # Keeps the omnia:* WIT in step with its copies, the omnia-sdk bindings, and the registry
└── docs/                       # This documentation
```

Production backends live in the sibling [`omnia-backends`](https://github.com/augentic/omnia-backends) repository, one crate per service, each implementing `Connect` plus the relevant `XxxClient` traits.

## Extending Omnia

A host and a backend meet through three `omnia-core` traits, with a macro generating each side. For the `runtime!` row `WasiKeyValue: Redis`:

```text
Redis: Connect + KeyValueClient          the backend the deployment connects
   |  runtime!: Backends { backend_0 } and impl Provides<WasiKeyValue> for Backends
   v
StoreCtx<Backends>                       one per guest store
   |  StoreCtx::view::<WasiKeyValue>():
   |  WasiKeyValue::view(backends.borrow(), &mut base.table, &base.grants)
   v
HostView<'_, dyn KeyValueClient>         #[host_ctx(client = KeyValueClient)]: the host's HasData::Data
   |  Host::add_to_linker(linker, StoreCtx::view::<Self>);
   |  the host's Host*WithStore impls borrow the view through Accessor::with
   v
wasmtime Linker                          omnia:keyvalue/* resolved for the guest
```

A backend implements the `<Name>Client` contract and never sees the view; a host's WIT functions borrow the view and never see the bundle. `runtime!` supplies the bundle's `Provides` impl per row, `#[derive(HostCtx)]` supplies the host's borrow and view, and `StoreCtx::view` joins them.

**Adding a WASI interface**: create `crates/wasi-<name>/` with the standard layout and define the WIT world in `wit/`. Then, in the crate:

- `wit/<name>.wit` opens with package docs, whose summary sentence is the published release's description. `wit/deps/types.wit` is a copy of `crates/wasi-types/wit/types.wit`, which `mise run wit-sync` keeps in step once it exists. The package joins the published packages and the `omnia:sdk` `imports` world by its place under `crates/wasi-*/wit`, with no list to edit.
- `src/lib.rs` binds the world with `wasmtime::component::bindgen!` under `imports: { default: store | trappable }`, mapping `omnia:types/types` onto `omnia_wasi_types::types` with `with` and its `error` onto the shared `omnia_wasi_types::Error` with `trappable_error_type`. The options leave out `tracing`, which logs every string argument and result in full, tokens and documents included. It defines the `<Name>Client` trait, declares `#[derive(Debug, HostCtx)] #[host_ctx(client = <Name>Client)] pub struct Wasi<Name>;`, and implements `Host<B>` as `impl<B: Provides<Self>>` to call each generated `add_to_linker(linker, StoreCtx::view::<Self>)` (a trigger host also overrides `run`).
- `src/resource.rs` holds the traits a backend implements for the interface's resources, such as key-value's `Bucket`.
- `src/*_impl.rs`, one per WIT interface, implement the generated `Host*WithStore` traits on `Wasi<Name>`, where `store` puts every function. A function borrows `HostView<'_, dyn <Name>Client>` through `Accessor::with`, reaching the backend through `.client` and WIT resources through `.table`. The view takes the interface's `Host*` traits as empty impls.
- `src/default_impl.rs` is `<Name>Default`, the in-tree backend. The guest bindings are generated into `omnia-sdk` by `mise run bindgen`.
- A `test-programs` program and its paired e2e row prove the interface from a real guest (see the [testing policy](guides/testing-policy.md)); unit tests cover only deterministic logic no guest boundary reaches.

**Adding a backend**: create a crate (usually in the `omnia-backends` repo), implement `Connect` with a `FromEnv`-derived `ConnectOptions`, implement the `XxxClient` trait(s) for the interfaces it serves, and add `#[ignore]`-gated live tests. No runtime-core changes are required — backends plug in through the `runtime!` host map.

## Related Documentation

- [Getting Started](getting-started.md) — first build and run
- [Configuration reference](reference/configuration.md) — env vars and manifest format
- [wasmtime Component Model](https://docs.wasmtime.dev/api/wasmtime/component/)
- [WIT Format](https://component-model.bytecodealliance.org/design/wit.html)
- [examples/README.md](../examples/README.md) — running the examples
