## 0.40.0

Unreleased

### Fixed

- Refuse a misspelt `[[mount]]` key at startup, naming the key ([#580](https://github.com/augentic/omnia/issues/580)).
- **Breaking:** A load naming a package registry with an unsupported configured backend or preferred protocol now fails as `unsupported`, not `unavailable`, so the SDK classifies it as permanent rather than retryable. Named `local` registries remain supported. Errors from the deployment-routed registry client keep their existing classification ([#582](https://github.com/augentic/omnia/issues/582)).
### Added

- `omnia_wasi_types::{page_size, MAX_PAGE, distinct}`, the listing and batch rules the store hosts share, and `omnia_wasi_types::{Revision, Precondition}`, the conditional-write types key-value and blob storage share ([#570](https://github.com/augentic/omnia/issues/570)).
- **A guest can learn which commands a completion's worker ran:** a request that sets `observe` gets a `commands` list in its reply: each command the backend's worker started, where it started, its exit status and the tail of its output, the latest 256 at most. A backend that cannot observe its worker refuses such a request as `unsupported`, and a request that does not ask gets an empty list. The SDK sets it with `Request::observe` and `Question::observe`, and `Question::ask_with_reply` returns the reply beside the typed answer. `omnia_test::host::ScriptedModel` scripts runs with `running`, refuses with `unobserved`, and records the opt-in as `Seen::observe` ([#624](https://github.com/augentic/omnia/issues/624)).

### Changed

- A zero listing `limit` fails as `invalid` with one message, `a listing limit must be at least 1`, on every host that lists. A docstore query read ``a query `limit` must be at least 1`` and a version-control page ``a page `limit` must be at least 1`` ([#570](https://github.com/augentic/omnia/issues/570)).
- **Blob etags and key-value revisions are one Rust type:** `omnia_wasi_blobstore::Etag` re-exports `omnia_wasi_types::Revision`, as `omnia_wasi_keyvalue::Revision` does, and both crates' `Precondition` is `omnia_wasi_types::Precondition`. Every existing import path still works. A crate that implemented a trait for both `Etag` and `Revision` keeps one of the two impls, and an etag's `Debug` text reads `Revision(..)` ([#570](https://github.com/augentic/omnia/issues/570)).
- **Breaking: `omnia:model` is `0.2.0`.** `completion.request` gains `observe` and `types.reply` gains `commands`, so a guest built against `0.1.0` does not load. omnia 0.39 is the last release that serves `0.1.0`. No guest used it, so this release serves `0.2.0` alone rather than both side by side ([#624](https://github.com/augentic/omnia/issues/624)).
- **Model backends report their worker's commands:** `omnia_wasi_model::Request` gains `observe` and `Answer` gains `runs`, a `Vec<CommandRun>`, so code that builds either by struct literal sets the new field. `ModelClient` gains `observes_worker`, which defaults to `false`. A backend that returns `true` lists every command its worker started in `Answer::runs` where `observe` is set, and a client that wraps another forwards the wrapped client's. A guest that builds `completion::Request` or reads `Reply` by struct literal handles `observe` and `commands` ([#624](https://github.com/augentic/omnia/issues/624)).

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
