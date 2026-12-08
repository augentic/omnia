# Omnia WASI Types

This crate provides `omnia:types`, the WIT types every Omnia interface
shares.

## Interface

- `error` is the failure every `omnia:*` call reports. Each package's
  `types` interface uses it, and says what each case means for that
  interface.
- `timestamp` is an instant, in milliseconds since the Unix epoch.
- `json` is a JSON document, as UTF-8 text.

## Bindings

- **Guest**: `omnia-sdk` binds every `omnia:*` package in one world, so a
  guest matches one `Error` whichever interface returned it.
- **Host**: this crate binds `omnia:types` once, and every host crate maps
  its vendored copy onto that binding with `bindgen!`'s `with`. So every
  host returns this crate's `Error`. Every host still defines the `types`
  instance on the linker, and a later host reopens it.
- An `anyhow::Error` that holds an `Error` converts to that `Error`, so a
  backend picks the kind a guest sees. Any other failure converts to
  `Error::Other`, with its full context chain.

## Limits

- `Limits` holds the most bytes one guest call may make a host buffer,
  256 `MiB` by default.
- Each backend states its `Limits` through its client trait's `limits`
  method, and its host fails a call past them as `invalid`.

## Store rules

The store hosts apply these rules alike:

- `page_size` turns a guest's listing `limit` into the entries a page
  holds. No limit holds `MAX_PAGE`, 1,000, and a larger one is capped at
  it. A zero limit is `invalid`.
- `distinct` refuses, as `invalid`, a batch that names a key more than
  once, before anything is written.
- `Revision` is a token for one stored state of a value, and
  `Precondition` is what must hold for a write to take effect. Key-value
  storage re-exports both, and blob storage re-exports `Revision` as
  `Etag`.

## License

MIT OR Apache-2.0
