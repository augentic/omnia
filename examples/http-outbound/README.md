# Outbound HTTP Example

Demonstrates outbound HTTP from inside a handler: relaying an origin's response, and caching it in an `omnia:keyvalue` bucket with `omnia_sdk::http::cache`.

The guest serves two routes, each fetching `{UPSTREAM_URL}/resource`:

- `GET /proxy` sends the request with `omnia_sdk::http::send` and relays the origin's status, headers, and body.
- `GET /cached` fetches through `HttpCache` with `Cache-Control: max-age=300` and `If-None-Match: "v1"`. The first request reaches the origin and the response is stored in the `default` bucket for 300 seconds. Every request after that is answered from the bucket.

## Quick Start

`UPSTREAM_URL` is read from the runtime's environment through `omnia:config`, which serves it because the runtime compiles it into `ConfigDefault`'s keys. Any origin that answers `GET /resource` with a 2xx status will do, so the example needs an internet connection or a local origin:

```bash
UPSTREAM_URL=https://httpbin.org/anything RUST_LOG="info,omnia_wasi_http=debug,omnia_sdk::http::cache=debug" make example http-outbound
```

To build the guest and run the host as separate steps, see the [examples README](../README.md#quick-start).

## Test

```bash
# relayed from the origin on every call
curl -i http://localhost:8080/proxy

# first call: origin hit, response stored under the request's store_key
curl -i http://localhost:8080/cached

# second call: served from the bucket; no upstream request is logged
curl -i http://localhost:8080/cached
```

Both `/cached` responses carry `ETag: "v1"`, the request's entity-tag the cache stamps. With the `RUST_LOG` above, the second call logs `cache hit` and `omnia_wasi_http` logs only one outbound request for it.

The header contract (the directives, the strong single entity-tag, and what is and is not stored) is documented on the [`omnia_sdk::http::cache`](../../crates/sdk/src/http/cache.rs) module.

## Client Certificates (mTLS)

The default `wasi-http` host supports mutual TLS on outbound requests. Set a `Client-Cert` header containing the base64-encoded PEM bundle (client certificate followed by its private key). The host strips the header before sending, decodes it into a TLS identity, and issues the request through a one-off client that presents the certificate. The header never reaches the origin server.

```rust
use base64ct::{Base64, Encoding};

// PEM bundle: certificate first, then the private key.
let pem = std::fs::read("client-bundle.pem")?; // or fetch from omnia:vault
let request = http::Request::builder()
    .method(Method::GET)
    .uri("https://mtls.example.com/resource")
    .header("Client-Cert", Base64::encode_string(&pem))
    .body(String::new())?;

let response = omnia_sdk::http::send(request).await?;
```

Keep the private key out of guest source: load it from `omnia:vault` or configuration at runtime. An invalid or malformed bundle fails the request with an internal error before any connection is attempted.

Before the bundle becomes a TLS identity the host validates its **first certificate** — the identity presented to the server. It is rejected if its Extended Key Usage excludes `clientAuth` (a server-only certificate), if it is itself a CA certificate, if its Key Usage does not permit signing, or if it is outside its validity window. A certificate with no Extended Key Usage extension is accepted, per RFC 5280. Chain certificates following it (intermediate and root CAs) are **not inspected**: a bundle of `leaf + intermediate CA + root CA` passes; only a CA certificate placed *first*, where the identity certificate belongs, fails.
