## 0.40.0

Unreleased

### Fixed

- SQL queries preserve their ordered column names when no rows match, including results from scripted backends ([#636](https://github.com/augentic/omnia/issues/636)).
- One built-in WebSocket connection can no longer consume multiple invocation slots, and a slow trigger no longer loses unread messages from the shared incoming queue. The server also flushes its reply when the peer closes ([#557](https://github.com/augentic/omnia/issues/557)).
- Refuse a misspelt `[[mount]]` key at startup, naming the key ([#580](https://github.com/augentic/omnia/issues/580)).
- An operator's `service.namespace` and `service.version` in `OTEL_RESOURCE_ATTRIBUTES` now win over omnia's defaults, including empty values ([#579](https://github.com/augentic/omnia/issues/579)).
- A delimited blob listing no longer returns the same page and cursor forever when a name under a folded prefix continues past U+10FFFF, as the in-memory default allows ([#637](https://github.com/augentic/omnia/issues/637)).
- A request on the in-memory messaging default fails with `unsupported` and publishes nothing, as `omnia-kafka` does. `MessagingDefault` published the request and answered at once with a canned `ACK` that nothing sent, so a request to a topic nothing serves passed locally. Request-reply now needs a backend that serves it, such as `omnia-nats` ([#583](https://github.com/augentic/omnia/issues/583)).
- Grants that reach the same things are equal however they are written, so an entry that another covers no longer makes `Runtime::register` or a guest's load refuse an active guest as `active under other grants` ([#682](https://github.com/augentic/omnia/issues/682)).

### Added

- A backend can keep directories from every guest. A host lists them in `Host::private_directories`, and a VCS backend in `VcsClient::private_directories`. Both default to none, so existing hosts and backends are unchanged. Before any guest runs, assembly refuses a mount that shares, contains, or lies beneath one, whether or not a guest holds it, and names both in the error ([#721](https://github.com/augentic/omnia/issues/721)).
- `omnia:mounts@0.1.0` and `omnia_sdk::mounts` let a caller lend a named directory to a linked guest without changing its standing grants. The callee sees the preopen on calls started while the lend lives ([#678](https://github.com/augentic/omnia/issues/678)).
- Guest errors can attach JSON with `omnia_sdk::Error::with_detail`. The `detail` field appears in command JSON and HTTP error bodies only when attached. Command text is unchanged. Rust callers that construct or exhaustively destructure `ErrorBody` must account for its new field ([#668](https://github.com/augentic/omnia/issues/668)).
- A guest can ask to write a mount with `{ name = "out", writable = true }` in `[guest.grants]` or `[plugins.grants]`, `{ name: "out", writable: true }` in `runtime!`, or `Grants::writable_mounts` in Rust. The deployment must also make the mount writable. The same access applies to the guest's preopen, `omnia:vcs` and the workspaces it lends a model ([#639](https://github.com/augentic/omnia/issues/639), [#682](https://github.com/augentic/omnia/issues/682)).
- `omnia_wasi_websocket::Endpoint::handled` acknowledges an incoming event after processing. The default releases events from the built-in server, so a backend that wraps it need not override the method, and does nothing for other backends ([#557](https://github.com/augentic/omnia/issues/557)).
- `omnia_wasi_types::{page_size, MAX_PAGE, distinct}`, the listing and batch rules the store hosts share, and `omnia_wasi_types::{Revision, Precondition}`, the conditional-write types key-value and blob storage share ([#570](https://github.com/augentic/omnia/issues/570)).
- `omnia_wasi_messaging::Endpoint::request` has a default that fails with `Error::Unsupported` and sends nothing, so a backend that serves no request-reply need not implement it. `MessagingDefault` uses it ([#583](https://github.com/augentic/omnia/issues/583)).
- `HTTP_FIRST_BYTE_TIMEOUT_MS` (default 10 seconds) and `HTTP_BETWEEN_BYTES_TIMEOUT_MS` (default 60 seconds) limit how long `HttpDefault` waits for an outbound reply's first byte and between its body bytes, when a request sets no timeout of its own. `0` is refused ([#556](https://github.com/augentic/omnia/issues/556)).
- A guest's router takes a WebSocket handler: `Handlers::websocket` registers one handler, as `async fn(Event)` or `async fn(Context, Event)`, for every event the deployment routes to the guest, and `omnia_sdk::websocket::export!` binds the router fn as the guest's `omnia:websocket` export. `omnia_sdk::websocket::handle` dispatches one event through a router for a hand-written export. A handler's error reaches the host under the host's error class, and leaves the connection open ([#673](https://github.com/augentic/omnia/issues/673)).

### Changed

- **A guest loads by path only from a mount the deployment names.** List the read-only mount names in `[plugins] paths`, in `runtime!` as `plugins: { paths: [...] }`, or with `Manifest::plugin_paths`. With no names listed, no path loads are allowed. Writable mounts can sit inside unnamed read-only mounts. Declared guests and release loads are unchanged. Rust `PluginsConfig` struct literals must include `paths` or use `..PluginsConfig::default()` ([#684](https://github.com/augentic/omnia/issues/684)).
- **A declared guest must state its grants.** Add `[guest.grants]` or `grants = "all"` to a manifest entry, `grants: { … }` or `grants: all` to a `runtime!` entry, or `.grants(Grants::all())` to an unrestricted Rust `GuestEntry`. Direct `run <component>` remains unrestricted ([#683](https://github.com/augentic/omnia/issues/683)).
- A guest's mounts and inherited variables are resolved at admission and shared by its invocations. Host API changes ([#679](https://github.com/augentic/omnia/issues/679)):
  - `StoreCtx::mounts() -> Arc<Reach>` and `omnia_wasi_vcs::Place::mounts() -> &Reach` replace the invocation's `MountRegistry` with resolved guest access. `Reach::entries() -> &[ReachedMount]` retains `name`, `host_path` and `dir` field access and the current `writable()` method. `ReachedMount::deployment_writable()` exposes the deployment's setting separately.
  - `MountRegistry::entries() -> &[Arc<omnia_core::Mount>]` shares deployment entries instead of returning `&[omnia_core::Mount]`. `Runtime::mounts()` still returns the deployment registry. `Runtime::reach() -> Arc<Reach>` provides its shared unrestricted guest list for host-side loading. `Reach` and `ReachedMount` are re-exported by `omnia`.
  - `Plugins::load` takes the calling invocation's `&Reach` after its caller grants. Host implementations constructing `WasiPluginsView` add `mounts: Arc<Reach>` from the store. `PluginLoader::load` is unchanged.
- **A grant's `mounts` entry is read-only unless it asks for write.** If a guest writes a mount it names, replace the bare name with a write request. Otherwise startup still succeeds but writes fail. Guests without grants keep the deployment's access. The guest loader still loads no component beneath a writable mount ([#682](https://github.com/augentic/omnia/issues/682)).
- **A registered mount's `writable` is a method.** A host that reads `writable` from a `MountRegistry` entry calls `mount.writable()`. Among a store's mounts it reports the access the guest's grants give, and `omnia_core::Mount` now names the entry type ([#682](https://github.com/augentic/omnia/issues/682)).
- **SQL backends implement one required `Connection::query(sql, params, limits) -> FutureResult<ResultSet>`.** The rows-only query and the `select` and `select_within` methods are removed. Implementations return column names even for empty results and stop reading rows when their total `Row::byte_size()` would exceed the supplied limit. Direct Rust callers pass limits and read `ResultSet::rows`. **`ScriptedTables::on_query` takes a `ResultSet` instead of `Vec<Row>`**, with explicit columns and rows; `omnia_test::host::sql` re-exports the type. Guest code is unchanged ([#636](https://github.com/augentic/omnia/issues/636)).
- **Built-in WebSocket connections handle messages in order.** Later messages and pings wait for the current handler. Direct readers of `Endpoint::events` must call `handled(&event)` after each event; `WebSocketHandler::handle` does this for its callers ([#557](https://github.com/augentic/omnia/issues/557)).
- A zero listing `limit` fails as `invalid` with one message, `a listing limit must be at least 1`, on every host that lists. A docstore query read ``a query `limit` must be at least 1`` and a version-control page ``a page `limit` must be at least 1`` ([#570](https://github.com/augentic/omnia/issues/570)).
- **Blob etags and key-value revisions are one Rust type:** `omnia_wasi_blobstore::Etag` re-exports `omnia_wasi_types::Revision`, as `omnia_wasi_keyvalue::Revision` does, and both crates' `Precondition` is `omnia_wasi_types::Precondition`. Every existing import path still works. A crate that implemented a trait for both `Etag` and `Revision` keeps one of the two impls, and an etag's `Debug` text reads `Revision(..)` ([#570](https://github.com/augentic/omnia/issues/570)).
- Removed: the contract checks `omnia_test::contract::state::conflict`, `omnia_test::contract::state::json_revision` and `omnia_test::contract::document::filter_limits`, which only repeated other checks. `state::revision` and `state::json` now cover what they checked, and `document::all` no longer opens a `filterlimits` collection ([#572](https://github.com/augentic/omnia/issues/572)).
- Removed: `MountRegistry::match_identity` and `MountRegistry::ancestry`, which nothing called. A host matches a lent descriptor with `Reach::lookup` and places a path with `Reach::beneath` or `MountRegistry::beneath`.
- **An outbound HTTP request with no timeout of its own no longer waits for ever.** A stalled reply head or body fails with `connection-read-timeout`. The SDK's `fetch` reports either as `unavailable` instead of returning a partial body as a success. Long polls, slow uploads and streams with long gaps can set their own timeouts, or an operator can raise the defaults ([#556](https://github.com/augentic/omnia/issues/556)).
- `omnia_wasi_http::ConnectOptions` has the fields `first_byte_timeout` and `between_bytes_timeout`. A struct literal naming every field adds them or ends with `..ConnectOptions::default()`. `HttpDefault` refuses options with either set to zero when it connects ([#556](https://github.com/augentic/omnia/issues/556)).
- Each send of the guest metric totals carries every metric under a resource entry of its own, rather than grouping metrics that share a resource and scope. The points and their order are unchanged ([#576](https://github.com/augentic/omnia/issues/576)).
- On `wasm32`, `omnia-test` builds the `build` module and the `Seen` types, and leaves out only the `host` harness, so an ungated dependency line still resolves on both targets ([#673](https://github.com/augentic/omnia/issues/673)).
- **A blob read of more bytes than its backend's limit, and a copy or rename of an object larger than it, now fail as `invalid` before reading any bytes.** Guests can still read a larger externally written object in ranges within the limit (`256 MiB` by default unless `BlobStoreClient::limits` states another) ([#551](https://github.com/augentic/omnia/issues/551)).

### Fixed

- `FromRow` and `Settings` read a raw-identifier field under its plain name ([#581](https://github.com/augentic/omnia/issues/581)).
- Lending a model workspace subpath that names a file returns `not-found`, and one that escapes the mount through a symlink returns `denied`, rather than `other` ([#584](https://github.com/augentic/omnia/issues/584)).

---

Release notes for previous releases can be found on the respective release branches of the repository.

<!-- ARCHIVE_START -->
* [0.39.x](https://github.com/augentic/omnia/blob/release-0.39.0/RELEASES.md)

- [0.38.x](https://github.com/augentic/omnia/blob/release-0.38.0/RELEASES.md)
- [0.37.x](https://github.com/augentic/omnia/blob/release-0.37.0/RELEASES.md)
- [0.36.x](https://github.com/augentic/omnia/blob/release-0.36.0/RELEASES.md)
- [0.35.x](https://github.com/augentic/omnia/blob/release-0.35.0/RELEASES.md)
- [0.34.x](https://github.com/augentic/omnia/blob/release-0.34.0/RELEASES.md)
- [0.33.x](https://github.com/augentic/omnia/blob/release-0.33.0/RELEASES.md)
- [0.32.x](https://github.com/augentic/omnia/blob/release-0.32.0/RELEASES.md)
- [0.31.x](https://github.com/augentic/omnia/blob/release-0.31.0/RELEASES.md)
- [0.30.x](https://github.com/augentic/omnia/blob/release-0.30.0/RELEASES.md)
- [0.29.x](https://github.com/augentic/omnia/blob/release-0.29.0/RELEASES.md)
- [0.28.x](https://github.com/augentic/omnia/blob/release-0.28.0/RELEASES.md)
- [0.27.x](https://github.com/augentic/omnia/blob/release-0.27.0/RELEASES.md)
- [0.25.x](https://github.com/augentic/omnia/blob/release-0.25.0/RELEASES.md)
- [0.23.x](https://github.com/augentic/omnia/blob/release-0.23.0/RELEASES.md)
- [0.22.x](https://github.com/augentic/omnia/blob/release-0.22.0/RELEASES.md)
- [0.21.x](https://github.com/augentic/omnia/blob/release-0.21.0/RELEASES.md)
- [0.20.x](https://github.com/augentic/omnia/blob/release-0.20.0/RELEASES.md)
- [0.19.x](https://github.com/augentic/omnia/blob/release-0.19.0/RELEASES.md)
- [0.18.x](https://github.com/augentic/omnia/blob/release-0.18.0/RELEASES.md)
- [0.17.x](https://github.com/augentic/omnia/blob/release-0.17.0/RELEASES.md)
- [0.16.x](https://github.com/augentic/omnia/blob/release-0.16.0/RELEASES.md)
- [0.15.x](https://github.com/augentic/omnia/blob/release-0.15.0/RELEASES.md)
