## 0.40.0

Unreleased

Omnia 0.40.0 makes guest access explicit, lets linked guests share a directory for a call, and upgrades Wasmtime to 52.0.0 for security fixes.

### Upgrading from 0.39

- **Every declared guest needs explicit grants.** Add `[guest.grants]` in TOML, `grants: { … }` in `runtime!`, or `.grants(…)` on `GuestEntry`. To keep unrestricted access, use `grants = "all"`, `grants: all`, or `.grants(Grants::all())`. Direct `run <component>` is unchanged.
- **Mount grants are read-only by default.** For a guest that writes to `out`, use `mounts = [{ name = "out", writable = true }]` in its grants. The deployment must also make `out` writable. A bare name still allows reads, but writes fail.
- **Opt in to loading plugins by path.** List the exact read-only mount names in `[plugins]`, for example `paths = ["plugins"]`. Without this list, guests cannot load code by path. Declared guests and registry releases are unaffected.
- **Rebuild precompiled guests.** Wasmtime 52 fixes a bug that could let a guest abort the host ([RUSTSEC-2026-0691](https://github.com/augentic/omnia/issues/732)). Rerun `omnia compile` whenever the runtime's Wasmtime version changes, including patch upgrades. Existing raw `.wasm` components still work.

### New features

- **Lend a directory to a linked guest.** A build tool can now write to an output directory without permanent access to the project. Enable `link`, register `WasiMounts`, and use `omnia_sdk::mounts::lend_directory` (`omnia:mounts@0.1.0`). Dropping the lend stops sharing on subsequent calls.
- **Return structured errors.** `omnia_sdk::Error::with_detail` adds JSON to HTTP and command error responses without changing status or exit codes. Rust callers that construct or exhaustively match `ErrorBody` must account for the new `detail` field.
- **Route WebSocket events through the SDK.** Register a handler with `Handlers::websocket` and export the router with `omnia_sdk::websocket::export!`.

### Runtime changes and fixes

- Startup rejects unknown mount keys and mounts that overlap a backend's private directories, even if the mount is read-only.
- The built-in WebSocket server handles messages in order per connection. Other connections can still make progress. Direct subscribers must call `Endpoint::handled(&event)` after each event. `WebSocketHandler` does this automatically.
- Outbound HTTP requests now default to 10 seconds for the first byte and 60 seconds between body bytes. Set `HTTP_FIRST_BYTE_TIMEOUT_MS` and `HTTP_BETWEEN_BYTES_TIMEOUT_MS` for slower services. Per-request timeouts take precedence.
- In-memory messaging now returns `unsupported` for request-reply instead of sending a request and returning a fabricated acknowledgement.
- Blob reads, copies and renames now respect the backend's byte limit (256 MiB by default). Read larger objects in ranges. Delimited listings no longer repeat a page indefinitely.
- Omnia preserves `service.namespace` and `service.version` from `OTEL_RESOURCE_ATTRIBUTES`.
- `Settings` and `FromRow` now look up Rust fields such as `r#type` without the `r#` prefix.

### For host and backend authors

- **SQL queries preserve column names even when no rows match.** Replace `select` and `select_within` with `Connection::query(sql, params, limits)`. Respect the byte limit and return a `ResultSet` with columns and rows. `ScriptedTables::on_query` also takes a `ResultSet`.
- Omnia resolves mounts and inherited environment variables when it admits a guest. `StoreCtx::mounts` and `Place::mounts` now expose the guest's `Reach`. Pass it to `Plugins::load` and use `mount.writable()` to check write access.
- When constructing `omnia_wasi_http::ConnectOptions`, set `first_byte_timeout` and `between_bytes_timeout` or use `..ConnectOptions::default()`.
- Align direct Wasmtime dependencies with version 52. Guests that use `wasip3` types alongside `omnia-sdk` should upgrade `wasip3` to 0.12.

Thanks to @keith-chew-phl for their [first contribution](https://github.com/augentic/omnia/pull/716).

[Full changelog](https://github.com/augentic/omnia/compare/v0.39.0...v0.40.0)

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
