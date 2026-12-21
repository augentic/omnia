## 0.40.0

Released 2026-12-21

### Added

- **Lend a directory to a linked guest** without changing its standing grants. Enable `link`, register `WasiMounts`, and call `omnia_sdk::mounts::lend_directory` (`omnia:mounts@0.1.0`) ([#719](https://github.com/augentic/omnia/pull/719)).
- Attach JSON to HTTP and command errors with `omnia_sdk::Error::with_detail`. Account for the new optional `detail` field when constructing or exhaustively matching `ErrorBody` ([#723](https://github.com/augentic/omnia/pull/723)).
- Register a WebSocket handler with `Handlers::websocket` and export the router with `omnia_sdk::websocket::export!` ([#674](https://github.com/augentic/omnia/pull/674)).

### Changed

- **Require explicit grants for every declared guest.** Add `[guest.grants]` in TOML, `grants: { … }` in `runtime!`, or `.grants(…)` on `GuestEntry`; to keep unrestricted access, use `grants = "all"`, `grants: all`, or `.grants(Grants::all())` ([#716](https://github.com/augentic/omnia/pull/716)).
- **Make named mount grants read-only by default.** To let a guest write to a writable deployment mount, replace the bare name with `mounts = [{ name = "out", writable = true }]` in its grants or use `Grants::writable_mounts` in Rust ([#680](https://github.com/augentic/omnia/pull/680), [#685](https://github.com/augentic/omnia/pull/685)).
- **Require SQL backends to implement `Connection::query(sql, params, limits)`** in place of `select` and `select_within`. Return a `ResultSet` with column names even when no rows match, and pass the same type to `ScriptedTables::on_query` ([#672](https://github.com/augentic/omnia/pull/672)).
- Resolve mounts and inherited environment variables when admitting a guest. Use the guest's `Reach` from `StoreCtx::mounts` or `Place::mounts`, pass it to `Plugins::load`, and check write access with `mount.writable()` ([#686](https://github.com/augentic/omnia/pull/686)).
- Handle WebSocket messages in order on each connection. Call `Endpoint::handled(&event)` after each event if subscribing directly; `WebSocketHandler` does this automatically ([#654](https://github.com/augentic/omnia/pull/654)).
- Default outbound HTTP waits to 10 seconds for the first byte (`HTTP_FIRST_BYTE_TIMEOUT_MS`) and 60 seconds between body bytes (`HTTP_BETWEEN_BYTES_TIMEOUT_MS`). Add `first_byte_timeout` and `between_bytes_timeout` to `ConnectOptions` literals or use `..ConnectOptions::default()` ([#657](https://github.com/augentic/omnia/pull/657)).
- Apply the backend's byte limit (256 MiB by default) to blob reads, copies and renames. Read larger objects in ranges ([#675](https://github.com/augentic/omnia/pull/675)).
- Use one Rust type for blob `Etag` and key-value `Revision`. Keep only one implementation of any trait previously implemented for both types ([#638](https://github.com/augentic/omnia/pull/638)).
- Export each guest metric under its own resource entry without changing the data points or their order ([#661](https://github.com/augentic/omnia/pull/661)).
- Show how to share a router between HTTP and messaging in the examples, and keep `examples/http` as the hand-written WASI export example ([#667](https://github.com/augentic/omnia/pull/667)).

### Fixed

- Reject unknown `[[mount]]` keys at startup and name the offending key ([#635](https://github.com/augentic/omnia/pull/635)).
- Return `unsupported` for in-memory messaging requests instead of acknowledging them without a reply ([#671](https://github.com/augentic/omnia/pull/671)).
- Advance to the next page when listing blobs with a delimiter, even for names containing the highest Unicode code point ([#670](https://github.com/augentic/omnia/pull/670)).
- Preserve `service.namespace` and `service.version` from `OTEL_RESOURCE_ATTRIBUTES` ([#648](https://github.com/augentic/omnia/pull/648)).
- Read fields such as `r#type` without the `r#` prefix in `Settings` and `FromRow` ([#641](https://github.com/augentic/omnia/pull/641)).
- Report `not-found` for a model workspace path that names a file and `denied` for a symlink that escapes the mount ([#646](https://github.com/augentic/omnia/pull/646)).
- Return `unsupported` instead of `unavailable` for unsupported named registry protocols so the SDK treats the error as permanent ([#649](https://github.com/augentic/omnia/pull/649)).
- Fail WIT verification if the registry lists a release but cannot read it, rather than treating the version as unpublished ([#642](https://github.com/augentic/omnia/pull/642)).

### Removed

- Remove `MountRegistry::match_identity` and `MountRegistry::ancestry`. Use `Reach::lookup` for a directory or `Reach::beneath` for a path ([#720](https://github.com/augentic/omnia/pull/720)).
- Remove duplicate `omnia_test::contract` checks `state::conflict`, `state::json_revision` and `document::filter_limits`. Use `state::revision`, `state::json` and `document::all` instead ([#653](https://github.com/augentic/omnia/pull/653)).

### Security

- **Upgrade to Wasmtime 52.0.0** to fix a guest-triggered host abort ([RUSTSEC-2026-0691](https://github.com/augentic/omnia/issues/732)). Rerun `omnia compile` after every Wasmtime version change, including patches, and align direct dependencies with Wasmtime 52 and `wasip3` 0.12 ([#735](https://github.com/augentic/omnia/pull/735)).
- **Allow guests to load code by path only from named read-only mounts.** List the mount names under `[plugins]`, for example `paths = ["plugins"]`; omitting `paths` disables path loads ([#715](https://github.com/augentic/omnia/pull/715)).
- Refuse to start when a mount overlaps a backend's private directory, even if the mount is read-only ([#728](https://github.com/augentic/omnia/pull/728)).

**Full Changelog**: https://github.com/augentic/omnia/compare/v0.39.0...v0.40.0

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
