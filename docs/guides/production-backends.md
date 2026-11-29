# Production Backends

The in-tree `*Default` backends make development friction-free, but production deployments usually need real infrastructure. The [`omnia-backends`](https://github.com/augentic/omnia-backends) repository provides drop-in implementations of the same WASI interfaces against real services. Swapping one in changes a single line in your host runtime — guests are untouched.

> [!WARNING]
> *Production* here means a real service in place of an in-memory default, not a hardened release. Omnia and `omnia-backends` are both pre-release, pre-hardening software, and neither has yet been hardened or independently audited for security. Read the [Security Model](../security-model.md) before a deployment runs untrusted guests.

## What's available

| Backend crate | Service | WASI interface(s) |
| ------------- | ------- | ----------------- |
| `omnia-redis` | Redis | keyvalue |
| `omnia-nats` | NATS / JetStream | keyvalue, messaging, blobstore |
| `omnia-kafka` | Apache Kafka (optional Schema Registry) | messaging |
| `omnia-postgres` | PostgreSQL | sql |
| `omnia-mongodb` | MongoDB | blobstore |
| `omnia-azure-blob` | Azure Blob Storage | blobstore, package store |
| `omnia-azure-table` | Azure Table Storage | docstore |
| `omnia-azure-vault` | Azure Key Vault | vault |
| `omnia-azure-id` | Azure Managed Identity | identity |
| `omnia-genai` | LLM provider APIs (OpenAI, Anthropic, Gemini, ...) | model |
| `omnia-cursor` | `cursor-sdk-bridge` | model |

The model backends (`genai`, `cursor`) are covered in [Model Completions and MCP](model-completions.md). Guest telemetry needs no production backend: `OtelDefault` sends it to the collector the host's own telemetry goes to.

`omnia-azure-blob` can also be the package store. `package_store: AzureBlob` keeps every package a generated runtime fetches in the backend's container, which every copy of a service shares. Its blobstore view refuses that container, so a guest cannot read the store.

## Swapping a backend

A backend is any type that implements `omnia::Connect` (connection management) plus the `XxxClient` trait for its interface. In the `runtime!` macro, replace the default with the production client:

```rust
use omnia_redis::Client as Redis;
use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_keyvalue::WasiKeyValue;
use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiKeyValue: Redis,        // was: KeyValueDefault
    }
});
```

Add the backend crate to your host's `Cargo.toml`. Each `omnia-backends` release line pairs with one omnia line, and the [omnia-backends release notes](https://github.com/augentic/omnia-backends/blob/main/RELEASES.md) say which. Use the line that pairs with your omnia version:

```toml
[dependencies]
omnia-redis = "0.32"
```

While the `omnia-backends` `main` branch needs omnia changes that are not yet on crates.io, its Cargo workspace patches every omnia crate it uses to omnia's git repository via `[patch.crates-io]`, following omnia's `main` branch. Its `Cargo.lock` fixes the omnia commit a build uses, and `cargo update` moves it to the latest. The patch is removed before each release, so each release is built and tested against the published omnia it pairs with. To build against a sibling checkout instead, those entries switch to `path = "../omnia/crates/<dir>"`, where `<dir>` is the crate's name without its `omnia-` prefix (`core` for `omnia-core`), or `omnia` for `omnia` itself. A host in a Cargo workspace of its own that needs unreleased omnia takes the backend crates from the `omnia-backends` git repository and patches the omnia crates to omnia's git repository itself, since Cargo ignores a dependency's patches.

## Choosing a backend at startup

Cargo features decide which backends a binary links. The row decides which of them connects, at startup. Two shapes cover it.

**A profile** is a second `runtime!` in a sibling module, and a `main` that calls one of them. It repeats the whole runtime. Reach for it when the deployments differ by more than the backend.

**A `match` row** keeps one runtime and chooses in the row. The scrutinee is any expression over a type the product owns, and each arm names a backend, with options or without. Only the arm taken connects, so the other backend's environment need not be set. The product's enum is the completeness check: Rust refuses a `match` that misses a variant.

```rust
pub enum ModelBackend {
    Cursor,
    #[cfg(feature = "genai")]
    Genai,
}

impl ModelBackend {
    pub fn from_env() -> anyhow::Result<Self> {
        match std::env::var("MODEL_BACKEND").as_deref() {
            Ok("cursor") | Err(std::env::VarError::NotPresent) => Ok(Self::Cursor),
            #[cfg(feature = "genai")]
            Ok("genai") => Ok(Self::Genai),
            other => anyhow::bail!("MODEL_BACKEND: no linked model backend for {other:?}"),
        }
    }
}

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

An arm takes a `#[cfg]`. The feature decides what is linked, and the scrutinee decides what connects. Each row has its own scrutinee, so rows choose independently. The variable and its values are the product's; omnia never sees the enum.

A `match` row does not make a host optional. Every arm names a backend. A value the scrutinee rejects fails startup at `connecting backends`, as a failing options expression does. The grammar is in the [`runtime!` reference](../reference/runtime-macro.md#choosing-a-backend-at-boot).

## Configuration

Every backend reads its connection settings from environment variables at startup (the `FromEnv` pattern). The most common ones:

| Backend | Key variables |
| ------- | ------------- |
| Redis | `REDIS_URL` (default `redis://localhost:6379`), `REDIS_MAX_RETRIES` |
| NATS | `NATS_ADDR`, `NATS_TOPICS`, `NATS_JWT`/`NATS_SEED` |
| Kafka | `KAFKA_BROKERS`, `COMPONENT`, `KAFKA_TOPICS`, `KAFKA_CONSUMER_GROUP`, `KAFKA_USERNAME`/`KAFKA_PASSWORD`, `KAFKA_REGISTRY_URL` |
| PostgreSQL | `POSTGRES_URL`, `POSTGRES_POOL_SIZE`; named pools via `POSTGRES_POOLS` + `POSTGRES_URL__<NAME>` |
| MongoDB | `MONGODB_URL` (must include a default database) |
| Azure Blob | `AZURE_BLOB_ENDPOINT`; service-principal via `AZURE_TENANT_ID`/`AZURE_CLIENT_ID`/`AZURE_CLIENT_SECRET`, else `az login` |
| Azure Table | `AZURE_STORAGE_ACCOUNT`, `AZURE_STORAGE_KEY`, optional `AZURE_TABLE_ENDPOINT` (Azurite) |
| Azure Key Vault | `AZURE_KEYVAULT_URL` + Azure credentials |
| Azure Identity | `IDENTITY_CLIENT_ID` (the user-assigned identity behind `default`; unset, the system-assigned one); named identities via `IDENTITY_NAMES` + `IDENTITY_CLIENT_ID__<NAME>` |
| OpenTelemetry | none of its own: the runtime reads `OTEL_EXPORTER_OTLP_ENDPOINT` and the other `OTEL_EXPORTER_OTLP_*` variables, and `OtelDefault` sends guest telemetry to that collector (see [Configuration](../reference/configuration.md#general)) |

Each crate's README in the `omnia-backends` repository documents its complete variable set.

A guest opens a binding by name, `default` unless it names another. A production backend serves `default` from its main connection and each further name from the configuration that declares it. `omnia-postgres`, for one, serves `default` from `POSTGRES_URL` and a guest's `sql::open("eventstore")` from `POSTGRES_URL__EVENTSTORE`, once `POSTGRES_POOLS` lists `eventstore`.

## Verifying against the real service

Backend crates ship `#[ignore]`-gated **live tests** (`tests/live.rs`) that drive the backend's `XxxClient` implementation against the real service. They never run in CI; run them locally with the service up and credentials set:

```bash
# example: Redis
export REDIS_URL=redis://localhost:6379
cargo nextest run -p omnia-redis --run-ignored all
```

This is the recommended smoke test after wiring a new backend into a deployment.
