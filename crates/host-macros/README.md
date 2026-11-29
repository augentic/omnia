# omnia-host-macros

Procedural macros for generating host-side WebAssembly Component Runtime infrastructure.

## Overview

This crate provides the macros that meet at the seam between a WASI host and the backends a deployment connects:

- **`runtime!`**, for a deployment: generates the backend bundle, the linker wiring, and the entry point from a declarative map of which WASI interfaces and backends the runtime needs, instead of hand-writing them.
- **`#[derive(HostCtx)]`**, for a host crate: generates the borrowed view a `Wasi<Service>` host assembles over its backend, so the bundle `runtime!` emits can serve it.
- **`#[derive(FromEnv)]`**, for a backend crate: generates the loaders that read a backend's connection options from environment variables, so `runtime!` can connect it.

## Usage

Add `omnia` to your dependencies (the `runtime!` macro is re-exported from the `omnia` crate):

```toml
[dependencies]
omnia = { workspace = true }
```

Then declare your runtime as a map of `Host: Backend` pairs:

```rust,ignore
use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_keyvalue::WasiKeyValue;
use omnia_wasi_otel::{OtelDefault, WasiOtel};
use omnia_redis::Client as Redis;

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiKeyValue: Redis,
    }
});
```

Each key is a **host type** from a `omnia-wasi-*` crate (`WasiHttp`, `WasiKeyValue`, ...); each value is a **backend type** implementing that interface's client trait (`KeyValueClient` for `WasiKeyValue`) — an in-tree default (`HttpDefault`, `KeyValueDefault`, ...) or a production client from the [`omnia-backends`](https://github.com/augentic/omnia-backends) repo.

A backend may carry a connect-options expression — `WasiBlobStore: Filesystem(opts)` lowers to `Connect::connect_with(opts)` instead of the env-sourced `Connect::connect()`, compiling the configuration in. Rows sharing a backend type share one connection, so their options must be written identically on every row (or omitted on every row); empty parentheses are rejected. `package_store:` names a backend as the package store and shares that rule with a `hosts:` row of the same type.

A row may choose its backend at boot. The value is a `match` whose scrutinee is any expression and whose arms each name a backend, with options or without; only the arm taken connects, so the other arm's options expression does not run. An arm's `#[cfg]` is kept: the feature decides what is linked, and the scrutinee decides what connects. Rows whose `match` is written identically share one connection. The grammar is in the [`runtime!` reference](https://github.com/augentic/omnia/blob/main/docs/reference/runtime-macro.md#choosing-a-backend-at-boot).

## Configuration Format

```rust,ignore
omnia::runtime!({
    mode: server,          // optional: `server` (default) or `command`
    manifest: concat!(env!("CARGO_MANIFEST_DIR"), "/omnia.toml"),  // optional default manifest
    package_store: AzureBlob,  // optional: the backend that keeps fetched packages
    hosts: {
        HostType: BackendType,
        // ...
    }
});
```

- **`mode: server`** — trigger hosts (`WasiHttp`, `WasiMessaging`, `WasiWebSocket`) run servers and drive guests per request.
- **`mode: command`** — the runtime drives the guest's `wasi:cli/run` export once and exits with its status. A backend-less command runtime is valid: `omnia::runtime!({ mode: command });` With a compiled-in deployment (`manifest:` or inline manifest keys), the binary is a *direct command*: no host `run` grammar, argv passes to the command guest verbatim. Command mode routes to the sole static `wasi:cli/run` exporter, or to the guest entry marked `command: true`.
- **`manifest:`** — a path expression compiled into the generated `main` as the default manifest, used only when the command line supplies no positional wasm, `--manifest`, or `OMNIA_MANIFEST`. Anchor it with `env!("CARGO_MANIFEST_DIR")` to make it absolute at compile time.

### Inline manifest keys

Instead of a `manifest:` path, the deployment can be written inline — the keys mirror the `omnia::Manifest` schema (`omnia.toml` as Rust) and expand to a `Manifest` value compiled in as the same lowest-precedence fallback:

```rust,ignore
omnia::runtime!({
    guests: [                                        // the components embedded in the binary
        {
            name: "responder",                       // optional: the path's file stem otherwise
            path: concat!(env!("CARGO_MANIFEST_DIR"), "/responder.wasm"),
            routes: { messaging: ["orders.>"] },     // inbound routes targeting this guest
        },
        {
            path: concat!(env!("CARGO_MANIFEST_DIR"), "/router.wasm"),   // the guest `router`
            routes: { http: ["/"], websocket: ["chat.*"] },
        },
    ],
    mounts: [
        { name: ".", path: concat!(env!("CARGO_MANIFEST_DIR"), "/workspace"), writable: true },
    ],
    plugins: {                                       // optional: where `package:` guests come from
        store: "~/.app/store",                       // every package kept here, by reference
        registries: include_str!("wasm-pkg.toml"),   // where one the store lacks is fetched from
    },
    hosts: { /* ... */ }
});
```

`guests:` lists the components compiled into the deployment. Each entry's `path:` is embedded with `include_bytes!`, so it is a string literal or a macro that expands to one — `concat!(env!("CARGO_MANIFEST_DIR"), ..)` anchors a path in the crate, `env!("GUEST_WASM")` reads one a `build.rs` emitted — and the artifact — raw `.wasm` or `omnia compile` output — must exist when the host crate compiles. The guest is named by the file's stem (`responder.wasm` is `responder`) unless `name:` says otherwise; the name is the identity it registers under and is dispatched by, so a caller dispatching to `responder` finds it whatever the file was called. `routes:` declares the guest's inbound routes, one pattern list per trigger, with the declaring guest as the implicit target; `command: true` marks the command-mode target. `grants: { env: [..], mounts: [..], interfaces: [..] }` narrows what the guest reaches, and a list the block omits grants nothing; without the block the guest reaches everything the deployment has. `package: "ns:name@1.0.0"` in place of `path:` names an exact registry package, fetched at the guest's first use — the first time a route, the command drive, a link call, a host dispatch, or an `omnia:plugins/loader.load` names it — and named by the reference without its version (`acme:tool@1.2.3` is `acme:tool`) unless `name:` says otherwise; `digest: "sha256:…"` pins the bytes either kind must hash to. A package admits raw `.wasm` alone; embedded bytes admit either format. `plugins:` is where a package comes from: `store:` the directory every package is kept in, flat, one `namespace_name@version.wasm` file per release (a leading `~/` expands against `$HOME` at start-up; a release there is served with no registry consulted and never replaced, and a store beneath a writable mount is refused at start-up), and `registries:` the wasm-pkg configuration (the file's contents, so `include_str!` is the idiom) a release the store lacks is fetched through and then written to the store once; a block with neither key, and the retired top-level `registries:` key, are compile errors. `mounts:` are the directories preopened into every guest whose grants reach them; a read-only one is also a root the loader reads a component from when a guest names a path beneath it, a writable one never is. Every other value is a Rust expression; anchor mount paths with `env!("CARGO_MANIFEST_DIR")` (relative paths resolve against the run-time working directory). `manifest:` and the inline keys are mutually exclusive — a manifest-file deployment declares the same things in the TOML (`[[guest]]`, `[[mount]]`, `[plugins] store = ".."` with `registries.path = "wasm-pkg.toml"`), where a guest's component is read at its first use rather than embedded.

Nothing declares what guests call between themselves: every import a guest makes outside the runtime's own `wasi:` and `omnia:` namespaces is relayed to the guest exporting it (the `link` feature), and nothing in the invocation opts into the guest loader — omnia links its host at assembly whenever it is built with the `loader` feature (worlds that do not import `omnia:plugins/loader` never see it), and a `load` of a declared name goes through the same first-use seam every other use does.

## Generated Code

The macro generates a private `runtime` module containing:

### `Backends` bundle

A `Clone` struct with one connected backend per declared `Host: Backend` wiring, plus its `omnia::ConnectAll` impl whose `connect()` connects every backend concurrently and whose `package_store` returns the backend `package_store:` names. Its shape makes it an `omnia::Backends`, the bound every runtime type puts on a bundle. Its fields are positional (`backend_0`, `backend_1`, ...), so two backends whose paths end in the same name never share one. A `package_store:` backend is one of those fields, shared with a `hosts:` row of the same type. A `match` row is one of those fields, an enum with one variant per arm: `connect` builds the variant the scrutinee selects, and `borrow` matches it back to the host's borrow. A deployment that declares no backends and no `package_store:` uses the library's `()` bundle, so nothing is generated.

```rust,ignore
#[derive(Clone)]
struct Backends {
    // ... one field per declared backend
}

impl omnia::ConnectAll for Backends {
    // connect every backend concurrently
    async fn connect() -> Result<Self> { /* ... */ }

    // the backend `package_store:` names, when the runtime names one
    fn package_store(&self) -> Option<Arc<dyn omnia::PackageStore>> { /* ... */ }
}
```

### Bundle accessor impls

For each `hosts:` row, the macro emits one uniform `omnia::Provides` impl exposing the bundle's backend field; `omnia::StoreCtx::view` turns it into the host's linker-facing view. The impl is keyed by the host type itself (`Provides<WasiKeyValue>` for the row `WasiKeyValue: Redis`) — its `omnia::HostCtx` impl carries the borrow shape, so no names are derived from the host and third-party hosts wire the same way.

### `main` entry point

A `#[tokio::main]` `main` that delegates to `omnia::main::<Backends, Hooks>` with the invoking crate's package name as the program name (telemetry's component name and, in command mode, the command guest's `argv[0]`), where `Hooks` is a generated `pub struct` implementing `omnia::Wiring<B>` for every bundle `B` that `Provides` each declared host (the generated `Backends` among them): `Wiring::link` links every declared host into the deployment's linker before `omnia::Deployment::assemble`; `Wiring::serve` runs every declared host's `run`, which only a trigger host overrides. The guest loader is not wired by the macro: `omnia::Deployment::assemble` links its host and installs the deployment's policy for every runtime alike. The host runtime is the library `omnia::Runtime<Backends>`; the macro does not emit a runtime type of its own.

The generated `main` handles the `run` and `compile` subcommands. `compile` runs under the compile-affecting settings its environment sets, and a runtime built without omnia's `jit` feature refuses it.

### `run` callable

A blocking `pub fn run(builder: omnia::DeploymentBuilder) -> Result<omnia::ExitStatus>` beside `main`. It applies the declared mode, builds the deployment, and delegates to `omnia::run::<Backends, Hooks>`. A binary with its own argument surface mounts the runtime in-process through `run` instead of being the generated `main` — it supplies the deployment as an `omnia::Manifest` (loaded with `Manifest::load(path)?`, synthesized with `Manifest::from_wasm(path)?`, or built fluently with `Manifest::new()`, mounts, the store, and registries included) via `omnia::DeploymentBuilder::new().manifest(manifest)`, plus the command's arguments for a `mode: command` runtime, and maps the returned `ExitStatus` onto its own exit contract.

### `manifest` and `run_with`

`pub fn manifest() -> omnia::ManifestSource` returns the compiled-in deployment (`manifest:` path or inline manifest keys; an empty inline manifest when neither is declared), and `pub async fn run_with<B>(builder, backends: B) -> Result<omnia::ExitStatus>` builds the builder and drives the resulting deployment through `Hooks` over a bundle already in hand, connecting nothing. Together with `Hooks` they let a test run the binary's own wiring over test backends: `omnia_test::host::Deployment::from(runtime::manifest())` overlays the compiled-in manifest, and `run_with::<runtime::Hooks, _>` drives it.

All five are re-exported from the generated module as `pub use runtime::{Hooks, main, manifest, run, run_with};` (`#[allow(unused_imports, …)]`, so a nested-module invocation that uses only some stays warning-clean).

## The host side: `#[derive(HostCtx)]`

`runtime!` generates the bundle's half of the seam. A host crate generates its half with `#[derive(HostCtx)]` on its host type, naming the client trait the host is over in `#[host_ctx(client = ..)]`; `omnia_core::HostCtx` names both the trait and the derive, so one import brings both:

```rust,ignore
use omnia_core::{Host, HostCtx, Provides, StoreCtx};
use wasmtime::component::Linker;

/// Host-side service for `omnia:keyvalue`.
#[derive(Debug, HostCtx)]
#[host_ctx(client = KeyValueClient)]
pub struct WasiKeyValue;

impl<B: Provides<Self>> Host<B> for WasiKeyValue {
    fn add_to_linker(linker: &mut Linker<StoreCtx<B>>) -> anyhow::Result<()> {
        Ok(store::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?)
    }
}
```

For a host over the client trait `<Service>Client` the derive emits:

- **`wasmtime::component::HasData`** for the host, naming `omnia_core::HostView<'a, dyn <Service>Client>` as its `Data`: `pub struct HostView { pub client: &'a dyn <Service>Client, pub table: &'a mut ResourceTable }`, the borrowed view a host function reaches inside `Accessor::with`. The host's functions are its bindgen `Host*WithStore` impls, and each reaches its backend through `client` and WIT resources through `table`. The view takes the generated `Host*` traits as empty impls, and implements `omnia_core::HasTable`, so `omnia_core::get_cloned` looks a resource up through the accessor.
- **`omnia_core::HostCtx`** for the host — `Borrow<'a> = &'a dyn <Service>Client`, and `view` assembling the view from the borrow and the store's resource table. The derived view leaves out the guest's `Grants`, which `view` also receives.

The type must be non-generic and name exactly one `client`. A host with another borrow shape implements `HostCtx` by hand: `WasiHttp` borrows a `dyn HttpBorrow` and assembles the view type `wasmtime-wasi-http` owns, holding its outbound requests to the guest's `hosts` grant.

The emitted paths start at `::omnia_core`, which a capability crate depends on directly. A deployment crate that defines a host of its own reaches the derive as `omnia::HostCtx` and names that root in `crate`:

```rust,ignore
#[derive(Debug, omnia::HostCtx)]
#[host_ctx(client = FooClient, crate = omnia)]
pub struct WasiFoo;
```

How the two halves meet at run time, for the row `WasiKeyValue: Redis`:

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

Nothing in the chain names the host from outside: `runtime!` keys the `Provides` impl by the host type, `StoreCtx::view` reads the host's `HostCtx::Borrow`, and the derive supplies both the borrow and the view.

## Backend options: `#[derive(FromEnv)]`

A backend's `Connect::connect()` reads its options through `omnia_core::FromEnv`. A backend crate derives it on its options struct, naming each field's variable in `#[env(..)]`; `omnia_core::FromEnv` names both the trait and the derive, so one import brings both:

```rust,ignore
use omnia_core::FromEnv;

/// Options for the Redis backend.
#[derive(Clone, Debug, FromEnv)]
pub struct ConnectOptions {
    /// Redis URL (`REDIS_URL`, default `redis://localhost:6379`).
    #[env(from = "REDIS_URL", default = "redis://localhost:6379")]
    pub url: String,
    /// Buckets a guest may open (`KEYVALUE_BUCKETS`, comma-separated).
    #[env(from = "KEYVALUE_BUCKETS", default = "default", with = omnia_core::env::list)]
    pub buckets: Vec<String>,
}
```

Each field takes one of three shapes:

- **`from = "NAME"`** reads the variable `NAME`, parsed through the field type's `FromStr` or through the `with = path` the field names: any `fn(&str) -> Result<T, E>` whose `E` implements `Display`, such as the shared parsers in `omnia_core::env`. When the variable is unset, the field takes its `default = ".."`, an `Option` field is `None`, and any other field fails the load.
- **`default = ".."`** alone marks a field set in code, which no variable reads.
- **`nested`** loads a field whose type derives `FromEnv`. An `Option` field is `None` when every problem inside it is an unset variable.

The struct may name `#[env(validate = path)]`, a `fn(&Self) -> anyhow::Result<()>` every load runs once its fields parse. The derive emits:

- **`load_env()`**, **`with_env(self)`**, and **`load_from(lookup)`**, which load from the process environment, apply the variables that are set over a value built in code, and load through a lookup in place of the environment. A load fails with one error naming every required variable that is unset and every variable whose value does not parse, but never a value.
- **`omnia_core::FromEnv`**, over `load_env`, which `Connect::connect()` calls.
- **`Default`**, where every field has a `default` or is an `Option`, so `Connect::connect_with(..)` and tests build options with no environment.

As with `HostCtx`, the emitted paths start at `::omnia_core`. A crate that reaches the derive as `omnia::FromEnv` writes `#[env(crate = omnia)]`.

## Example: multiple runtime configurations

Different configurations can coexist as modules in one crate:

```rust,ignore
// Minimal HTTP server
mod http_runtime {
    use omnia_wasi_http::{HttpDefault, WasiHttp};

    omnia::runtime!({
        hosts: { WasiHttp: HttpDefault }
    });
}

// Full-featured runtime on NATS
mod full_runtime {
    use omnia_wasi_http::{HttpDefault, WasiHttp};
    use omnia_wasi_keyvalue::WasiKeyValue;
    use omnia_wasi_messaging::WasiMessaging;
    use omnia_wasi_blobstore::WasiBlobStore;
    use omnia_wasi_otel::{OtelDefault, WasiOtel};
    use omnia_nats::Client as Nats;

    omnia::runtime!({
        hosts: {
            WasiHttp: HttpDefault,
            WasiOtel: OtelDefault,
            WasiKeyValue: Nats,
            WasiMessaging: Nats,
            WasiBlobStore: Nats,
        }
    });
}
```

This provides:

- **Better readability**: The configuration is explicit and self-documenting
- **Less boilerplate**: No hand-written bundle, accessor impls, or entry point
- **Type safety**: Backend types are checked against the host's `*Client` trait at compile time
- **Flexibility**: Easy to create multiple runtime configurations in the same binary

## License

MIT OR Apache-2.0
