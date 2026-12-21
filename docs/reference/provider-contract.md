# Provider Contract

What a provider owes the application beyond the WIT signatures, and what each transport sets on an invocation. A guest reaches a provider only through the bindings in `omnia_sdk` ([Writing Guests](../guides/writing-guests.md#using-host-interfaces)). A backend conforms when the rows of every interface it serves pass and it meets the obligations no row covers ([Testing Omnia-Based Code](../guides/testing-omnia-code.md#contract-rows)).

- [What a provider is](#what-a-provider-is)
- [What each transport sets](#what-each-transport-sets)
- [Obligations](#obligations)
- [The application's half](#the-applications-half)

## What a provider is

A provider serves one `omnia:*` interface to a guest: the WASI host for the interface, such as `WasiKeyValue`, and the backend it runs over, such as `KeyValueDefault` or a production client from `omnia-backends`. A guest never names one; the deployment decides what backs each interface. Omnia's in-memory defaults are the reference, and each obligation says how omnia meets it.

## What each transport sets

A trigger host sets each invocation's metadata before the guest's router reads it as `Context::metadata`.

### HTTP

The `wasi:http` host stamps `x-deadline` on a request when it takes its slot of the [concurrency gate](configuration.md#concurrency-gate), and enforces that same deadline itself. In the guest, `http::export!` serves the request inside the `handler` span `http::trace` opens, which reads the stamped header.

### Messaging

The messaging host sets each delivery's `deadline`, which the router passes on as `Metadata::deadline`. A failure settles the delivery by whether the `omnia_sdk::Error` is permanent, with its code and description as the reason:

- A permanent failure rejects it, since no redelivery handles it. A `BadRequest`, such as the code `undecodable`, a `Conflict`, and an error with the code `invalid` or `unsupported` are permanent.
- A transient failure releases it, since it may succeed later. Any other failure is transient.

A provider's error codes reach the settlement through the guest library. A handler that passes up a host error of `invalid` or `unsupported` settles as rejected, since the same guest and backend fail the call again, as does a handler that raises either code itself. One that passes up `not-found`, `denied`, `unavailable`, or `other` settles as released, since an upstream may recover or an operator may fix a missing resource, credential, or grant.

A request route's reply goes to the delivery's `reply_to` through the `default` broker before the delivery is accepted, and a reply that fails to send settles it by the same rules. What a backend does with a rejected or released delivery is its own policy.

### Commands

`Router::run(argv)` reads `Metadata::from_env` under the program's prefix, and `Router::run_with(argv, &metadata)` takes the metadata explicitly. `command::export!` writes the returned `Response`'s `stdout` and `stderr`, then exits with its `exit`. A command runs uncapped, so it carries a deadline only when its environment sets `<PREFIX>_DEADLINE`.

### Deadline carriers

Every carrier holds the deadline as milliseconds since the Unix epoch:

| Transport | Carrier |
| --------- | ------- |
| HTTP | The `x-deadline` header, as decimal text |
| Messaging | The delivery's `deadline` |
| Command | The `<PREFIX>_DEADLINE` environment variable, as decimal text |

`Metadata::from_lookup` parses a text carrier into `Metadata::deadline`, and a value that does not parse reads as none. The host's stamp replaces any value the caller sent, because the deadline is the host's budget for the invocation.

## Obligations

What any provider owes the application beyond the WIT signatures, each with how Omnia meets it.

### Pass the shared rows

A backend conforms when the rows of every interface it serves pass and it meets the obligations no row covers. A row is an `async fn` in `omnia_test::contract` (behind the `contract` feature) that panics when the backend breaks it. A guest runs the rows over the bindings, against a host and its backend. Omnia runs them through `test-programs` guests over its in-memory defaults.

Rows cover `omnia:keyvalue`, `omnia:blobstore`, `omnia:docstore`, `omnia:sql`, `omnia:vault`, and `omnia:identity`. The rows of `omnia:vcs` cover a bookmark's precondition alone. No rows cover `omnia:config`, `omnia:messaging`, `omnia:model`, `omnia:otel`, or `omnia:websocket`.

No row covers:

- a call past its time limit, which fails with the code `unavailable`;
- a request a backend does not serve, which fails with the code `unsupported`, beyond blob attributes and preconditions, bookmark preconditions, optional document query features, and token scopes;
- every rule of an interface without rows.

### Enforce the argument rules

The same arguments fail the same way on every provider. Each failure is the shared `types::Error`, whose case names its class. `?` converts it into an `omnia_sdk::Error` under that code, a `ServerError` for every code but `unavailable`, which is a `BadGateway`:

- A zero TTL fails with the code `invalid`, and a TTL rounds up to the store's resolution.
- A name the deployment does not declare fails with the code `not-found`.
- A document query whose filter `Filter::check` refuses fails with the code `invalid`.
- A call on an object in a blob container that was never created fails with the code `not-found`.
- A blob write past its declared size or its backend's limit fails with the code `invalid`, and stores nothing.
- A blob read of more bytes than its backend's limit, or a copy or rename of an object larger than it, fails with the code `invalid`, and changes nothing.
- A SQL query whose result passes its backend's limit fails with the code `invalid`, and returns no rows.
- A request the provider does not serve fails with the code `unsupported`, and is never partly served. The [portable SQL dialect](sql.md#the-portable-dialect) and the [document query contract](docstore.md#query-contract) list what every provider serves.

Omnia enforces each rule in the layer this table names, so a backend owes only the rules given to it:

| Rule | Enforced by |
| ---- | ----------- |
| A zero TTL is `invalid` | The `omnia:keyvalue` host, for every backend. |
| A TTL rounds up | The SDK, to milliseconds, then each backend, to its store's resolution. |
| An undeclared name is `not-found` | Each backend, when it opens a bucket, a database, an identity, or a locker, and when it opens or first uses a collection. |
| A filter past its limits is `invalid` | The SDK, before the query reaches the host. The host traps a guest that passes the raw `filter` constructors past the same limits. |
| An uncreated container is `not-found` | Each blob backend. |
| A blob write past its size or limit is `invalid` | The `omnia:blobstore` host, for every backend. |
| A blob read of more bytes than its limit, or a copy or rename of a larger object, is `invalid` | The `omnia:blobstore` host, for every backend. |
| A SQL result past its limit is `invalid` | The `omnia:sql` host, for every backend. |
| An unserved request is `unsupported` | Each backend. |

The code a backend picks reaches the guest exactly over every `omnia:*` interface, since each carries the one `omnia:types` error, with one case per code. Elsewhere a code is best effort: the `wasi:*` interfaces have fewer error cases than there are codes, and the SDK maps each case to one code.

### Bound every call

No host call waits for ever, and a call that exceeds its bound fails with the code `unavailable`. Handlers set no timeouts of their own, so the transport also sets `Metadata::deadline` to the handler's budget. Omnia caps each HTTP and messaging invocation at `GUEST_TIMEOUT_MS` (30 seconds by default; see [Guest limits](configuration.md#guest-limits)) and stamps that expiry as the deadline. A command runs uncapped and carries none.

A host also keeps what one guest call makes it buffer within a limit its backend states, and a call past that limit fails with the code `invalid`.

### Mint request ids from a CSPRNG

A transport that mints a request id draws it from a CSPRNG. `Metadata::from_lookup` mints a missing id from the platform's CSPRNG on every target: `wasi:random` in a guest, and the operating system natively.

### Apply the tracing layer

Each request runs inside the `handler` span `http::trace` opens, carrying its ids, method, and route. `http::export!` and `http::serve` apply it inside a guest, and a host that serves a `Router` natively layers it itself. A delivery and a subcommand open the same span through the router's own dispatch.

## The application's half

The guest `clippy.toml` that omnia-exemplar's [`templates/guest`](https://github.com/augentic/omnia-exemplar/blob/main/templates/guest/core/clippy.toml) ships bans the process, clock, file system, network, and environment APIs a handler could reach around the host interfaces. Code that passes those bans reaches the outside world only through the bindings, so any provider that keeps this contract can serve it.
