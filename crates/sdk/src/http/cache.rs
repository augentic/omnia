//! An outbound response cache over an `omnia:keyvalue` bucket.
//!
//! [`HttpCache::fetch`] sends a request through [`fetch`](super::fetch), and
//! answers it from the bucket where its `Cache-Control` asks.
//! [`HttpCache::fetch_json`] reads the JSON of either answer. Caching is
//! opt-in per call site. A guest fetches through an [`HttpCache`] where it
//! wants cached responses, and through [`fetch`](super::fetch) elsewhere.
//!
//! The cache acts on three `Cache-Control` directives:
//!
//! - `max-age=<secs>` serves a stored response, or stores a successful one
//!   for that long. `max-age=0` does neither, since a request's `max-age` is
//!   the oldest response it accepts (RFC 9111 §5.2.1.1).
//! - `no-cache` goes to the origin past any stored response. Beside a
//!   `max-age` it stores the origin's response, a forced refresh.
//! - `no-store` goes to the origin and stores nothing.
//!
//! A request without `Cache-Control` passes through as sent. So does one
//! whose `Cache-Control` holds none of the three, since a cache ignores a
//! directive it does not recognise (RFC 9111 §5.2.3). Repeated
//! `Cache-Control` lines read as one list (RFC 9110 §5.3).
//!
//! The cache fails a request with the code `invalid`, before it leaves, when:
//!
//! - `no-store` meets `no-cache` or any `max-age`, in either order.
//! - `max-age` appears twice (RFC 9111 §4.2.1).
//! - `max-age` or `no-cache` comes without an `If-None-Match` of exactly one
//!   strong entity-tag (RFC 9110 §8.8.3). A weak tag, `*`, a bare token, and
//!   a list fail, and a second field line is a list. A comma inside the
//!   quotes belongs to the tag, so `"v1,v2"` is one entity-tag.
//! - The entity-tag holds `obs-text` octets, since [`Control::etag`] answers
//!   a `&str`.
//!
//! For a request the cache acts on:
//!
//! - A stored response answers only a request identical to the one that
//!   stored it, apart from `Cache-Control`. [`store_key`] names the entry
//!   after the request's method, URL, other headers, and body, so the
//!   entity-tag and any credentials are part of the name.
//! - `If-None-Match` is not forwarded, so the origin answers with the full
//!   resource.
//! - The response's `ETag` is the request's entity-tag, on a hit and a miss
//!   alike. Under `no-store` the origin's `ETag` stands.
//! - Only a complete 2xx response is stored, for `max-age` seconds. A `206
//!   Partial Content` is returned unstored, since RFC 9111 §3 lets only a
//!   cache that tracks ranges store one.
//! - Header values are stored as bytes, so `obs-text` survives (RFC 9110
//!   §5.5).
//! - The store never fails a request. A failed or corrupt read is a miss, and
//!   a failed write returns the origin's response unstored. Both log at
//!   `warn`.
//!
//! Every guest that can open the bucket can read each entry, and write over
//! it with a response another guest's identical request then receives.
//! Within one deployment, the only way to keep a guest away from the entries
//! is to leave `omnia:keyvalue` out of its grants' `interfaces`.
//!
//! So the cache keeps only what RFC 9111 lets a shared cache keep (§3, §3.5,
//! §4.1). It returns the origin's response unstored, and logs why at
//! `debug`, when:
//!
//! - The request carries `Authorization`, unless the response's
//!   `Cache-Control` holds `public`, `s-maxage`, or `must-revalidate`.
//! - The response's `Cache-Control` holds `private`, `no-store`, or
//!   `no-cache`, with or without field names. A `no-cache` response may be
//!   served only once the origin validates it, and this cache never asks.
//! - The response's `Vary` holds `*`, which no later request matches.
//! - The response's `Cache-Control` or `Vary` holds `obs-text`.
//!
//! [`HttpCache::keep_restricted`] stores these responses as well.

mod control;
mod envelope;

use std::time::Duration;

use bytes::Bytes;
use http::header::{CACHE_CONTROL, ETAG, IF_NONE_MATCH};
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

pub use self::control::Control;
use self::envelope::{deserialize, serialize};
use crate::keyvalue::Bucket;
use crate::{Error, Result};

/// An outbound HTTP response cache over a keyvalue [`Bucket`].
///
/// # Examples
///
/// ```rust,no_run
/// use bytes::Bytes;
/// use http::Request;
/// use http::header::{CACHE_CONTROL, IF_NONE_MATCH};
/// use omnia_sdk::http::cache::HttpCache;
/// use omnia_sdk::keyvalue;
///
/// # async fn cached() -> anyhow::Result<()> {
/// let cache = HttpCache::new(keyvalue::default().await?);
/// let request = Request::get("https://origin.example/resource")
///     .header(CACHE_CONTROL, "max-age=300")
///     .header(IF_NONE_MATCH, "\"v1\"")
///     .body(Bytes::new())?;
/// let response = cache.fetch(request).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct HttpCache {
    bucket: Bucket,
    keep_restricted: bool,
}

impl HttpCache {
    /// A cache storing responses in `bucket`.
    #[must_use]
    pub const fn new(bucket: Bucket) -> Self {
        Self {
            bucket,
            keep_restricted: false,
        }
    }

    /// Store the responses RFC 9111 keeps out of a shared cache as well.
    ///
    /// The [module docs](crate::http::cache) list them, such as a response to
    /// a request carrying `Authorization`. It holds for every request sent
    /// through this cache. Use it only where every guest that can open the
    /// bucket may read each of them.
    #[must_use]
    pub const fn keep_restricted(mut self) -> Self {
        self.keep_restricted = true;
        self
    }

    /// Send `request` to its origin, or answer it from the bucket.
    ///
    /// The header contract in the [module docs](crate::http::cache) decides
    /// which, and what is stored.
    ///
    /// # Errors
    ///
    /// - [`ServerError`](crate::ErrorKind::ServerError) with the code `invalid` for
    ///   malformed or conflicting caching headers, before any request leaves.
    /// - [`BadGateway`](crate::ErrorKind::BadGateway) with the code `unavailable` when
    ///   the origin does not answer.
    pub async fn fetch(&self, mut request: Request<Bytes>) -> Result<Response<Bytes>> {
        // pass through a request the cache does not act on
        let Some(control) = Control::maybe_from(request.headers())? else {
            return super::fetch(request).await;
        };

        // serve a stored response
        let key = store_key(&request);
        let etag = control.etag();
        if control.reads()
            && let Some(hit) = self.read_entry(&key, etag).await
        {
            return Ok(hit);
        }

        // ask the origin for the full resource
        request.headers_mut().remove(IF_NONE_MATCH);
        let mut response = super::fetch(request).await?;

        // stamp the request's entity-tag
        if !etag.is_empty() {
            let value = HeaderValue::from_str(etag).map_err(|e| {
                Error::server_error("invalid", format!("etag `{etag}` is not a header value: {e}"))
            })?;
            response.headers_mut().insert(ETAG, value);
        }

        // store a complete success a shared cache may keep
        if control.writes()
            && storable(response.status())
            && self.keeps(&control, response.headers())
        {
            self.write_entry(&key, etag, &response, control.max_age()).await;
        }

        Ok(response)
    }

    /// Answer `request` as [`fetch`](Self::fetch) does, require a 2xx status,
    /// and deserialize the body as JSON.
    ///
    /// # Errors
    ///
    /// - As [`fetch`](Self::fetch).
    /// - [`BadGateway`](crate::ErrorKind::BadGateway) when the answer, stored or fresh,
    ///   has a non-2xx status or a body that is not the JSON of an `O`.
    pub async fn fetch_json<O: DeserializeOwned>(&self, request: Request<Bytes>) -> Result<O> {
        super::json(self.fetch(request).await?)
    }

    fn keeps(&self, control: &Control, response: &HeaderMap) -> bool {
        if self.keep_restricted {
            return true;
        }
        let Err(e) = control.shareable(response) else {
            return true;
        };
        tracing::debug!("not caching the response for etag `{}`: {e:#}", control.etag());
        false
    }
}

// A cache only saves time and bandwidth (RFC 9111 §1), so its own faults
// never change the answer.
impl HttpCache {
    async fn read_entry(&self, key: &str, etag: &str) -> Option<Response<Bytes>> {
        let hit = match self.bucket.read(key).await {
            Ok(hit) => hit?,
            Err(e) => {
                tracing::warn!("cache read for etag `{etag}` failed, treating as a miss: {e:#}");
                return None;
            }
        };
        match deserialize(&hit) {
            Ok(response) => {
                tracing::debug!("cache hit for etag `{etag}`");
                Some(response)
            }
            Err(e) => {
                tracing::warn!(
                    "cache entry for etag `{etag}` is corrupt, treating as a miss: {e:#}"
                );
                None
            }
        }
    }

    async fn write_entry(&self, key: &str, etag: &str, response: &Response<Bytes>, max_age: u64) {
        tracing::debug!("caching response for etag `{etag}`");
        let bytes = match serialize(response) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(
                    "caching response for etag `{etag}` failed, returning it uncached: {e:#}"
                );
                return;
            }
        };
        let ttl = Some(Duration::from_secs(max_age));
        if let Err(e) = self.bucket.write(key, &bytes, ttl).await {
            tracing::warn!(
                "caching response for etag `{etag}` failed, returning it uncached: {e:#}"
            );
        }
    }
}

/// The keyvalue key the response to `request` is stored at.
///
/// The key is `http-cache.` followed by the lower-case hex SHA-256 of the
/// request apart from its `Cache-Control`:
///
/// - its method and URL;
/// - every other header, the entity-tag and any credentials included;
/// - its body.
///
/// The order of different headers does not change the key, but the order of
/// one header's repeated values does. Leaving `Cache-Control` out lets a
/// `no-cache` refresh replace the entry later requests read. The key is a
/// [portable](crate::keyvalue) key whatever the request holds, so every
/// backend accepts it.
#[must_use]
pub fn store_key(request: &Request<Bytes>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    // length-prefix each part, so no part can run into the next
    let mut digest = Sha256::new();
    let mut part = |bytes: &[u8]| {
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    };
    part(request.method().as_str().as_bytes());
    part(request.uri().to_string().as_bytes());
    let mut fields: Vec<_> =
        request.headers().iter().filter(|(name, _)| *name != CACHE_CONTROL).collect();
    fields.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
    for (name, value) in fields {
        part(name.as_str().as_bytes());
        part(value.as_bytes());
    }
    part(request.body());

    let mut key = String::from("http-cache.");
    for byte in digest.finalize() {
        key.push(char::from(HEX[usize::from(byte >> 4)]));
        key.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    key
}

fn storable(status: StatusCode) -> bool {
    status.is_success() && status != StatusCode::PARTIAL_CONTENT
}
