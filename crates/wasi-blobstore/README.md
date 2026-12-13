# Omnia WASI Blobstore

This crate provides the Blobstore interface for the Omnia runtime.

## Interface

Implements `omnia:blobstore`, the interface the SDK's `blobstore` module binds, over
one `BlobStoreClient` per backend.

- A guest opens a container by name and calls it through the handle `open`
  returns. A container that does not exist fails `open` with `not-found`.
  An absent object is `none`, not an error.
- Every backend stores the portable container and object names the SDK's
  `blobstore` module defines. A backend may reject any other name with `invalid`.
- `get` streams an object, or the `byte-range` of it a guest selects,
  clamped to the object's length. A read of more bytes than its backend's
  limit fails `invalid` before any bytes are read, and a guest can read a
  larger object in ranges within the limit.
- `put` streams an object in, and stores it only once the writer resolves
  `finished` with `ok`. A write past its declared size or its backend's
  limit, 256 `MiB` unless `BlobStoreClient::limits` states another, fails
  `invalid` and stores nothing.
- `copy` and `rename` fail `invalid` and change nothing when the source
  object is larger than its backend's limit.
- `list` answers one page of the names under a prefix, flat or folded at
  the next `/`, with the cursor that resumes it.
- `admin`, `uploads`, and `presign` are optional. `uploads` and `presign`
  are unstable. `omnia-sdk` carries their bindings raw, and a guest that
  generates its own enables the feature of each name.
- The host answers `unsupported` for what `Container` cannot express yet:
  - a `put` with attributes;
  - `list-containers`;
  - every `uploads` and `presign` call.
- An `etag` changes whenever an object's bytes change. It is the backend's
  own, or a digest of the bytes for a backend that keeps none.
- A precondition on `put`, `delete`, `copy`, or `rename` is checked in the
  same step as the write. One that fails changes nothing and answers a
  `conflict` with the current etag. A backend that cannot check one that way
  answers `unsupported`.

## Backend

- **Default**: In-memory implementation. Data is not persisted across restarts.

- **Production**: [`omnia-azure-blob`](https://github.com/augentic/omnia-backends/tree/main/crates/azure-blob) (Azure Blob Storage), [`omnia-filesystem`](https://github.com/augentic/omnia-backends/tree/main/crates/filesystem) (local filesystem, durable and network-free), [`omnia-mongodb`](https://github.com/augentic/omnia-backends/tree/main/crates/mongodb) (MongoDB), [`omnia-nats`](https://github.com/augentic/omnia-backends/tree/main/crates/nats) (NATS JetStream object store) — a one-line swap in the host, guests untouched (see the [Production Backends guide](https://github.com/augentic/omnia/blob/main/docs/guides/production-backends.md)).

## Usage

Add this crate to your `Cargo.toml` and use it in your runtime configuration:

```rust,ignore
use omnia_wasi_blobstore::{BlobStoreDefault, WasiBlobStore};

omnia::runtime!({
    hosts: {
        WasiBlobStore: BlobStoreDefault,
    }
});
```

## License

MIT OR Apache-2.0
