# `runtime!` Macro Reference

Every key the `omnia::runtime!` macro accepts, with exact semantics. The task-oriented walk-through — assembling your first runtime, choosing backends — is [Composing a Runtime](../guides/composing-a-runtime.md); manifests and multi-guest concepts are in [Multi-Guest Deployments](../guides/multi-guest-deployments.md).

## Key summary

| Key | Purpose | You need it when |
| --- | ------- | ---------------- |
| `hosts:` | The `Host: Backend` map — which WASI interfaces are linked and what implements them; a row may be a `match` that chooses its backend at boot | Always (except a backend-less command runtime) |
| `package_store:` | A backend that keeps every fetched package, connected with the bundle | Packages are kept in a backend such as Azure Blob |
| `mode:` | `server` (default) or `command` | Running jobs/CLIs instead of servers |
| `manifest:` | Compile in a default manifest *path* | You want `run` with no arguments to work |
| `guests:`, `mounts:`, `env:`, `plugins:` | Compile in a default manifest *value* (inline), the guests embedded | Same as `manifest:`, but self-contained — no TOML file and no `.wasm` beside the binary at run time |

There is no key for raw argv passthrough: a command-mode runtime with a compiled-in deployment is a [direct command](#direct-commands-raw-argv-passthrough) automatically.

## `hosts:`

Each entry is a `Host: Backend` pair, or a [`match`](#choosing-a-backend-at-boot) whose arms name the backends:

- The **host** type (`WasiHttp`, `WasiKeyValue`, ...) is the interface implementation from an `omnia-wasi-*` crate. It links the WASI functions into the wasmtime linker and, for trigger interfaces, runs a server.
- The **backend** type (`HttpDefault`, `KeyValueDefault`, or a production client such as `omnia_redis::Client`) is what the host delegates to. Every backend implements `omnia::Connect` and configures itself from environment variables at startup.

The macro generates a `Backends` bundle (one connected backend per entry, with one `omnia::Provides` accessor impl per row), the wiring that links each host and runs every host's `Host::run` (a no-op for capability hosts; the serve loop for trigger hosts), and a `#[tokio::main] main` that parses the CLI (`run` subcommand) and drives the runtime. A `match` row is one field, an enum with one variant per arm.

### Connect options

A backend name may carry a connect-options expression: `Host: Backend(options)` lowers to `Connect::connect_with(options)` instead of the env-sourced `Connect::connect()`, compiling configuration into the binary — a fixed storage root, a scripted test backend carrying state — rather than reading it from the environment at startup:

```rust
omnia::runtime!({
    hosts: {
        WasiKeyValue: Filesystem(FilesystemOptions::at(".omnia/storage")),
        WasiBlobStore: Filesystem(FilesystemOptions::at(".omnia/storage")),
        WasiOtel: OtelDefault,
    }
});
```

The expression's type is the backend's `Connect::ConnectOptions`. Rows sharing a backend type share one connection, so their options must be written identically on every row (or omitted on every row) — a mismatch is a compile error, as are empty parentheses (drop the `()` to connect from the environment).

### Choosing a backend at boot

A row's backend may be a `match`. The scrutinee is any Rust expression, and each arm names a backend, with options or without:

```rust
omnia::runtime!({
    mode: command,
    hosts: {
        WasiOtel: OtelDefault,
        WasiModel: match ModelBackend::from_env()? {
            ModelBackend::Cursor => Cursor(CursorOptions {
                shell_roots: roots(),
                ..CursorOptions::load_env()?
            }),
            #[cfg(feature = "genai")]
            ModelBackend::Genai => Genai(GenaiOptions {
                shell_roots: roots(),
                ..GenaiOptions::load_env()?
            }),
        },
    },
});
```

- Only the arm taken connects. The other arm's options expression does not run, so that backend's environment need not be set.
- An arm takes a `#[cfg]`. The feature decides what is linked, and the scrutinee decides what connects.
- An arm may have an `if` guard. The pattern's names stay in scope for that arm's options.
- The product's `match` is the completeness check. Rust refuses a `match` that misses a variant, so a backend added to the product's enum must get an arm. The scrutinee's type is the product's; the macro never names it.
- Each arm of `borrow` coerces to the host's borrow, as a field does. The macro names no client-trait method.
- Each `match` row has its own scrutinee, so rows choose independently.
- Two rows share a connection when their `match` is written identically. A `match` does not share with a `Host: Backend` row of an arm's type, and two matches that differ do not share.
- A `match` row does not make a host optional. Every arm names a backend, and a `match` with no arms is a compile error, as is an arm whose body is not `Backend` or `Backend(options)`. An unknown value fails startup at `connecting backends`, as a failing options expression does.

## `package_store:`

The backend that keeps every package the runtime fetches. It takes the same shapes as a `hosts:` row: a backend type, `Backend(options)`, or a [`match`](#choosing-a-backend-at-boot).

```rust
use omnia_azure_blob::Client as AzureBlob;

omnia::runtime!({
    package_store: AzureBlob,
    hosts: {
        WasiBlobStore: AzureBlob,
    },
});
```

`package_store: AzureBlob` names `omnia_azure_blob::Client`. `AzureBlob(options)` connects it with that expression, in place of the environment. The bundle connects the store with the other backends. A `hosts:` row naming the same type shares that connection, so the two write their connect options identically; a mismatch is a compile error naming both. A `match` shares only with a `match` written identically. A backend that serves guests and the store keeps the store out of guests' reach. `omnia-azure-blob` does: through `omnia:blobstore` it refuses a request that names the store's container.

The key needs omnia's `loader` feature. A runtime that names no store backend keeps packages in the [`store:`](#plugins-store-registries-grants) directory, or nowhere when it names none. `run_with` connects nothing and hands over no store. `Deployment::registry_source` still replaces the whole client, store included.

## `mode:`

- **`mode: server`** (default) — the runtime stays up and serves requests. Trigger hosts (`WasiHttp`, `WasiMessaging`, `WasiWebSocket`) listen for traffic and instantiate a fresh guest instance per request.
- **`mode: command`** — the runtime drives the guest's `wasi:cli/run` export exactly once, then exits with the guest's status. Unlike server triggers, command mode applies no `GUEST_TIMEOUT_MS` wall-clock cap — to the run itself or to any link dispatch made along its call chain.

Command mode has two entry surfaces, chosen by whether the deployment is compiled in. With a compiled-in deployment (`manifest:` or inline manifest keys) the binary is a [direct command](#direct-commands-raw-argv-passthrough): no host CLI, argv passes to the command guest verbatim. Without one, the standard `run … -- …` grammar applies — arguments after `--` are forwarded to the command guest as its argv (`args[0]` is the program name, supplied by the runtime). Either way only the command run receives them: a guest it calls or loads, and a guest a trigger serves, sees an empty argv. A `mode: server` runtime runs no command, so it refuses arguments at startup.

A backend-less command runtime is valid: `omnia::runtime!({ mode: command });`.

By default, command mode routes to the sole guest loaded at boot exporting `wasi:cli/run`; a deployment with no such exporter is inert: it warns and exits `0`. With several exporters, or a command guest that loads at first use (a manifest file's `[[guest]]`, a `package:`), mark one guest entry `command: true` — see [Command routing](#command-routing-command-true).

## `manifest:` (default manifest path)

Compiles a default manifest path into the generated `main`, used only when the command line supplies no source — no positional wasm, no `--manifest`, no `OMNIA_MANIFEST`:

```rust
omnia::runtime!({
    manifest: concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/omnia.toml"),
    hosts: {
        WasiHttp: HttpDefault,
    }
});
```

The value is any expression evaluating to a path. Anchoring it with `env!("CARGO_MANIFEST_DIR")` makes it absolute at compile time, so a bare `run` works from any working directory. Explicit sources always win; the compiled-in default is the lowest-precedence fallback.

`manifest:` and the inline manifest keys are mutually exclusive — a runtime compiles in a manifest path or a manifest value, not both.

## Inline manifest keys (`guests:`, `mounts:`, `env:`, `plugins:`)

The deployment `omnia.toml` expresses can also be written directly in the macro, mirroring the `omnia::Manifest` schema. The macro expands the keys to a `Manifest` value compiled into the generated `main` as the same lowest-precedence fallback as `manifest:` — with one difference: an inline `path:` guest is *embedded*, its component bytes compiled into the binary and loaded at boot, where a manifest file's guest is read from disk at its first use.

```rust
omnia::runtime!({
    guests: [                                        // the components embedded in the binary
        {
            name: "responder",                       // optional: the file's stem otherwise
            path: concat!(env!("CARGO_MANIFEST_DIR"), "/guests/responder.wasm"),
            routes: {
                messaging: ["orders.>"],             // inbound routes targeting this guest
            },
        },
        {
            path: concat!(env!("CARGO_MANIFEST_DIR"), "/guests/router.wasm"),   // the guest `router`
            routes: {
                http: ["/"],
                websocket: ["chat.*"],
            },
            grants: {                                // optional: present, it reaches only these
                env: ["ORDERS_*"],
                mounts: ["."],
                hosts: ["api.example.com"],          // the hosts it calls out to
                guests: ["responder"],               // the guests it calls or loads
                interfaces: [                        // the packages it imports code from
                    "wasi:cli", "wasi:clocks", "wasi:random", "omnia:otel",
                    "wasi:filesystem", "wasi:http", "omnia:websocket",
                    "acme:orders",                   // a package it calls `responder` through
                ],
            },
        },
    ],
    mounts: [
        { name: ".", path: concat!(env!("CARGO_MANIFEST_DIR"), "/workspace"), writable: true },
    ],
    env: {                                           // optional: the host variables guests see
        inherit: ["ORDERS_*", "TZ"],
    },
    plugins: {                                       // optional: where packages come from
        store: "~/.app/store",                       // every package kept here, by reference
        registries: include_str!("wasm-pkg.toml"),   // where one the store lacks is fetched from
        grants: {                                    // what a guest loaded by path or release reaches
            interfaces: ["wasi:cli", "wasi:clocks", "wasi:random", "omnia:otel"],
        },
    },
    hosts: {
        WasiHttp: HttpDefault,
    }
});
```

- `guests:` is a list of entries `{ path | package, name?, routes?, command?, digest?, grants? }` — see [Guest entries](#guest-entries-pathpackage-name-routes-command-digest-grants).
- `plugins:` is where a package comes from — the store every one is kept in and the registries one the store lacks is fetched through — and what a guest loaded at run time reaches; see [`plugins:`](#plugins-store-registries-grants).
- `mounts:` are the directories preopened into the sandbox of every guest that declares no grants, and of each guest whose `mounts` grant names them; each entry is `{ name, path, writable? }` (`writable` a literal bool, `false` by default). A mount at or beneath a writable mount's directory is refused at startup, so only read-only mounts nest. A read-only mount is also a root the guest loader reads a component from when a guest whose grants reach it names a path beneath it; a writable mount never is, and one that shares or nests a read-only mount's directory is refused at startup. A relative mount path resolves against the process working directory at run time, so anchor it with `env!("CARGO_MANIFEST_DIR")` as with `manifest:`.
- `env: { inherit: [..] }` names the host variables every guest sees, each a whole name or a prefix that ends in `*`; `*` alone passes every variable. A guest sees no other host variable, beyond the `RUST_LOG` and `NO_COLOR` the runtime sets, and a guest that declares grants sees only those its `env` grant names. An empty block is a compile error; `inherit: []` passes none. A malformed entry fails startup, naming it. On the `run` grammar, `--env` adds to the list of whichever manifest the run selects; a [direct command](#direct-commands-raw-argv-passthrough) has no `--env`, so this list is all its guests see.
- Every value other than a guest's `path:` is any Rust expression evaluating to the field's type (strings for names, route patterns, inherited variables, and grants, paths for mounts and the store, a `&'static str` or `String` of TOML for `registries`).
- `manifest:` and the inline keys are mutually exclusive; a manifest file declares the same things as `[[guest]]`, `[[mount]]`, `[env]`, and `[plugins]` — see [Configuration](configuration.md).

Nothing needs to declare what guests call between themselves. Every import a guest makes outside the runtime's own namespaces (`wasi:`, `omnia:`) is relayed to the guest exporting it, whichever it is. An import no guest exports is relayed too, so the deployment boots and the call fails — see [Multi-Guest Deployments](../guides/multi-guest-deployments.md#guests-calling-guests). A guest that declares grants imports a linked interface only when its `interfaces` grant names the package, and calls only the guests its `guests` grant names.

### Guest entries (`path`/`package`, `name`, `routes`, `command`, `digest`, `grants`)

- **`path: <literal or macro>`** — the component, embedded with `include_bytes!` and loaded at boot. Because `include_bytes!` takes a string literal (or a macro expanding to one), so does `path:`: `"guest.wasm"` reads relative to the invoking source file, `concat!(env!("CARGO_MANIFEST_DIR"), "/guests/app.wasm")` anchors a path in the crate, and `env!("APP_WASM")` reads a path a `build.rs` emitted with `cargo:rustc-env`. A computed path (`engine_component_path()`) is refused at compile time; a component read at run time is a `manifest:` file's `[[guest]]`. The artifact must exist when the host crate compiles; it may be raw `.wasm`, compiled at startup, or `omnia compile` output, deserialized at startup — embedded bytes were in the binary before any guest ran, so they load in either format (see the [security model](../security-model.md)). The repository's `examples` package compiles the guests its `cli-static` and `guest-link` hosts embed in a `build.rs` (through `omnia_test::build::Components`), so `cargo run --example cli-static` needs no guest build first.
- **`package: <expr>`** — instead of `path:`, an exact `namespace:name@version` package reference the runtime acquires through [`plugins:`](#plugins-store-registries-grants) at the guest's first use — the first time a route, the command drive, a link call, a host dispatch, or a guest's `loader.load(declared(..))` names it. It takes `routes:`, `command:`, and `digest:` like any other entry, and is named by the reference without its version (`acme:tool@1.2.3` is `acme:tool`) unless `name:` says otherwise. A package admits raw `.wasm` alone: it is read while guests run, so `omnia compile` output is refused however it hashes, and never written to the store. `path:` and `package:` together are a compile error.
- **`name: <expr>`** — the guest's name: the `GuestId` it registers under, is dispatched to, and is loaded as by a guest's `loader.load(declared("name"))`. Omitted, the `path:` file's stem names it — `guests/router.wasm` is `router`, `cli_wasm.wasm` is `cli_wasm` — and a `package:` reference without its version names it. Give a name when the file is not called what callers dispatch to, when two files share a stem, or when two versions of one package are declared; two guests of one name are refused at startup.
- **`routes: { http: [..], messaging: [..], websocket: [..] }`** — the guest's inbound routes, one pattern list per trigger (`http` prefixes, `messaging` topics, `websocket` routes), with the declaring guest as the implicit target. There is no top-level `routes:` key.
- **`command: true`** (a literal bool) — marks the guest as the command-mode target — see [Command routing](#command-routing-command-true).
- **`digest: "sha256:<64 hex>"`** (a string literal) — the digest the guest's bytes must hash to, checked before wasmtime sees them; a malformed pin is a compile error. Embedded bytes cannot change after the build, so a pin on a `path:` entry is a build-time check of the artifact; a pin on a `package:` entry holds the fetched bytes to the ones the invocation named. A `declared` load takes no digest of its own — the entry's pin is the one that holds.
- **`grants: { env, mounts, hosts, guests, interfaces }`** — what of the deployment the guest reaches, each key a list of expressions. Without the block the guest reaches everything, and startup logs its name. With it, a key the block omits grants nothing, `interfaces` included. An omitted `hosts` leaves the guest no outbound host, and an omitted `guests` no guest to call or load. The keys mean what a manifest's `[guest.grants]` keys mean — see [Configuration](configuration.md#deployment-manifest-omniatoml). A malformed entry fails startup, naming it, and a key outside the five is a compile error.

Any other guest key is a compile error naming the seven; the retired `on_demand:` and `wasm_only:` keys are unknown keys.

### `plugins: { store, registries, grants }`

Where a package comes from — a `package:` guest at its first use, and a release a loading guest names itself (`loader.load(release(..))`) — and what a guest loaded at run time reaches. Any key may stand alone; an empty block, and the retired top-level `registries:` key, are compile errors naming the block.

`store:` is the directory every package is kept in: flat, one file per release named `namespace_name@version.wasm` (`acme:tool@1.2.3` is `acme_tool@1.2.3.wasm`). The expression is a path; a leading `~/` is the operator's home, expanded against `$HOME` when the deployment builds (unset, startup fails), and any other relative path resolves against the process working directory. A release the store holds is served from it with no network and no registry consulted, whoever wrote it — `wkg get acme:tool@1.2.3 -o <store>/` or a plain `cp` stage one by hand, and a build that copies its own component there runs it with nothing fetched — so a stored release is final until its file is removed, and removing it is the refresh. Only that spelling is read: `acme:tool@1.2.3.wasm`, `tool.wasm`, and a tool's temporary files are not stored releases. The store may not lie beneath a writable mount, present or not, since a guest could then write what the deployment loads; it is refused at startup, naming the mount. The key is refused beside [`package_store:`](#package_store): the macro names both keys, and a manifest that names the directory is refused at startup, naming the directory. Without `store:` or `package_store:`, nothing fetched is kept.

`registries:` is the [wasm-pkg client configuration](https://github.com/bytecodealliance/wasm-pkg-tools) (TOML: `default_registry`, `namespace_registries`, `package_registry_overrides`, per-registry `[registry."..."]` backend settings) a release the store lacks is fetched through; the fetched bytes are verified against the registry's digest and written to the store once. The expression is the configuration's *contents* — `include_str!("wasm-pkg.toml")` is the idiom — lowered to `omnia::RegistryConfig::contents(..)` on the compiled-in manifest; a manifest file names a path instead (`[plugins] registries.path = "wasm-pkg.toml"`). A package resolves to its package override, else its namespace's registry, else `default_registry`; a package the configuration routes nowhere is refused, naming its namespace and the store file that would have served it, before any registry is dialled. The contents are parsed when the runtime assembles, so a malformed configuration fails startup, not the first use. Without `registries:`, a release the store lacks is refused typed. The same routing governs a package a loading guest names itself: the `endpoint` such a load may name serves only a namespace the configuration routes nowhere, and a package the configuration routes is fetched from its registry alone — naming another is refused; a release the store holds is served whatever registry the load names.

`grants:` takes the keys of a guest entry's [`grants:`](#guest-entries-pathpackage-name-routes-command-digest-grants) block, lowered to `Manifest::plugin_grants`. It is what a guest loaded by `path` or `release` reaches, within the grants of the guest that loaded it. Without it, such a guest runs under its loader's grants, and startup logs that. A guest a `declared` load names keeps its own entry's grants. A malformed entry fails startup, naming it.

Nothing in the invocation opts into the guest loader. When omnia is built with its non-default `loader` feature (`omnia = { version = "...", features = ["loader"] }`), `Deployment::assemble` links the `omnia:plugins/loader` host beside WASI — worlds that do not import it never see it — and installs the loader's grant — the invocation's guests as the names a `declared` load may ensure are loaded (through the same first-use seam every other use goes through), its read-only `mounts:` as the roots a `path` load may lie beneath, of those the loading guest's grants reach, and its `plugins:` as the store and routing a `release` load is acquired through and the grants a guest loaded by path or release runs under, within its loader's; without the feature a manifest declaring `plugins` or a `package:` guest is refused at startup, and a guest importing the loader fails at instantiation. An embedder wanting a store of its own names it with [`package_store:`](#package_store). One wanting a different acquirer, a source of its own, selects it on the built deployment with `Deployment::registry_source(..)` before `assemble`. The `loader` and `link` features are independent: loading a guest and dispatching to it are two capabilities, and a deployment that does both enables both.

Because mounts, guests, the environment, and the plugins block are deployment data, a test can overlay them without touching the binary's declaration: `omnia_test::host::Deployment::from(runtime::manifest()).mount(scratch.mount(false))` replaces the binary's `.` mount (mounts dedup by name, last wins, before any directory opens) and `runtime::run_with(...)` drives the same generated wiring over in-memory backends — see [Testing omnia code](../guides/testing-omnia-code.md).

## Command routing (`command: true`)

**You need this when command mode should not rely on the sole-exporter default** — a deployment with several boot-loaded guests exporting `wasi:cli/run`, or whose command guest loads at first use (a `package:` entry, or any `[[guest]]` in a manifest file), since only a guest loaded at boot can be the catch-all.

Marking one guest entry `command: true` routes command mode to that guest instead of the sole-exporter catch-all; a first-use guest so marked loads when the run drives it. The mark requires `mode: command`, and at most one guest may carry it — several are rejected at compile time (and, for a TOML manifest, at manifest validation). With several exporters the mark is also the safer form: a future guest accidentally exporting `wasi:cli/run` cannot flip the routing.

```rust
omnia::runtime!({
    mode: command,
    guests: [
        { path: "app.wasm", command: true },
        { path: "helper.wasm" },
    ],
});
```

The same mark is available in `omnia.toml` (`command = true` on a `[[guest]]` entry — see [Configuration](configuration.md)) and programmatically (`omnia::GuestEntry::new(name, source).command()`). This leg is fail-closed: a marked identity nothing supplies, or one whose component does not export `wasi:cli/run`, fails the run instead of exiting inert.

The program name — telemetry's component name and, in command mode, the `argv[0]` prepended to the command's arguments — is the invoking crate's package name (`CARGO_PKG_NAME`), which the macro compiles in; `DeploymentBuilder::program_name` sets it on a programmatic deployment, and one that sets none is `omnia`.

## Direct commands (raw argv passthrough)

**Shipping a binary whose command line belongs entirely to the guest** — a product CLI where `mybin greet Ada` must work, not `mybin run guest.wasm -- greet Ada` — needs no key at all: a `mode: command` runtime with a compiled-in deployment (`manifest:` or inline manifest keys) is a *direct command*.

A direct command has no host `run` grammar: the binary's argv belongs to the command guest. There is no `run` subcommand and no `--manifest`/`OMNIA_MANIFEST`/positional-wasm override — the deployment compiled into the binary is the only source, by design. The program name used for telemetry and prepended to the command guest's argv as `argv[0]` is the crate's package name.

Every argument passes through to the command guest untouched. The host also *reads* the verbosity flags on their way past — `-v`/`--verbose` and `-q`/`--quiet`, repeated as `-vv`, before any `--` — to set the process tracing level for the host console and every guest's `RUST_LOG` before the guest runs (the runtime's own crates stepping from a server's `warn` on the console; see [Verbosity flags](configuration.md#verbosity-flags)); it removes nothing, so the guest declares the same flags in its own grammar by flattening `omnia_sdk::command::Verbosity`, which lists them in its help and completions, accepts them, and refuses `-v` beside `-q` as its own usage error. Every other flag is the guest's to define; the guest's tracing filter is the `RUST_LOG` its WASI environment carries, which the host has already set to the filter it decided — the flag's level (else the process `RUST_LOG`'s, else the mode's default) with the process `RUST_LOG`'s targeted directives on top.

A `mode: command` runtime *without* a compiled-in deployment keeps the `run` grammar byte-for-byte — with no other way to name the guest, the positional wasm path and `--manifest` remain the entry surface.

## Composing the keys

The [`cli-static`](../../examples/cli-static/runtime.rs) example composes the inline manifest keys into a complete direct command deployment with no handwritten `main`; a product runtime that also loads adapters at run time composes every key:

```rust
omnia::runtime!({
    mode: command,
    guests: [
        { path: concat!(env!("OUT_DIR"), "/engine.wasm"), command: true },   // the guest `engine`
        { name: "target:mock", path: concat!(env!("CARGO_MANIFEST_DIR"), "/mocks/target.wasm") },
    ],
    plugins: {
        store: "~/.product/adapters",
        registries: include_str!("wasm-pkg.toml"),
    },
    mounts: [
        { name: "project", path: project_root(), writable: true },
    ],
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiModel: Cursor,
    }
});
```

## Generated items

The invocation expands to a private `runtime` module and re-exports five items from it:

| Item | Shape | Use |
| ---- | ----- | --- |
| `main` | `#[tokio::main] fn main() -> ExitCode` | The binary's entry point: connects the declared backends from the environment and drives the compiled-in deployment. |
| `run` | blocking `fn run(DeploymentBuilder) -> Result<ExitStatus>` | Build the builder, then mount the runtime in-process from a binary with its own argument surface. |
| `Hooks` | `pub struct Hooks` implementing `omnia::Wiring<B>` | The generated wiring — `link`, `serve` — generic over any bundle `B` that `Provides` each declared host. |
| `manifest` | `fn manifest() -> ManifestSource` | The compiled-in deployment (`manifest:` path or inline keys), for a test to overlay. |
| `run_with` | `async fn run_with<B>(DeploymentBuilder, B) -> Result<ExitStatus>` | Build the builder, then drive the deployment through `Hooks` over a bundle already in hand; nothing connects. |

`main` and `run` use the generated `Backends` bundle. `Hooks`, `manifest`, and `run_with` exist so a test drives the *same* wiring the binary runs — over `omnia_test::host::Backends`, say — without a second `runtime!` declaration in the test tree.
