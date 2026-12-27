use std::error::Error;
use std::fmt::Display;
use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{self, Poll, ready};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64ct::{Base64, Encoding};
use bytes::Bytes;
use futures::{Future, TryStreamExt};
use http::{Request, Response};
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt;
use omnia_core::{Connect, FromEnv, Grants};
use reqwest::redirect;
use tokio::time::{Instant, Sleep};
use tracing::instrument;
use wasmtime::component::ResourceTable;
use wasmtime_wasi_http::{
    Error as HttpError, RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
};

use super::{HttpBorrow, client_cert};

pub type FutureResult<T> = Box<dyn Future<Output = Result<T, HttpError>> + Send>;

/// Options for the default `wasi:http` backend.
///
/// A request's own `request-options` timeouts win over these. Loading refuses
/// zero limits and deadlines outside the clock's range, and so does
/// [`HttpDefault`] when it connects.
#[derive(Debug, Clone, FromEnv)]
#[env(validate = Self::validate)]
pub struct ConnectOptions {
    /// Connect timeout in seconds (`HTTP_CONNECT_TIMEOUT`, default 10; `0` is refused).
    #[env(from = "HTTP_CONNECT_TIMEOUT", default = "10")]
    pub connect_timeout: NonZeroU64,
    /// How long a request waits for the first byte of its reply (`HTTP_FIRST_BYTE_TIMEOUT_MS`, default 10s, min 1ms).
    ///
    /// It counts from when the request is sent, on top of the whole connect
    /// timeout, so it covers sending the request's body too. Past it, the
    /// request fails with `connection-read-timeout`.
    #[env(from = "HTTP_FIRST_BYTE_TIMEOUT_MS", default = "10000", with = omnia_core::env::millis)]
    pub first_byte_timeout: Duration,
    /// How long a reply's body may go without a byte (`HTTP_BETWEEN_BYTES_TIMEOUT_MS`, default 60s, min 1ms).
    ///
    /// The limit restarts at every chunk, so a body that keeps arriving,
    /// however slowly, is never cut. Past it, the body fails with
    /// `connection-read-timeout`.
    #[env(from = "HTTP_BETWEEN_BYTES_TIMEOUT_MS", default = "60000", with = omnia_core::env::millis)]
    pub between_bytes_timeout: Duration,
    /// Body writes a guest may buffer ahead of the network, for the responses it serves and the requests it sends (`HTTP_BODY_BUFFER_CHUNKS`, default 1).
    #[env(from = "HTTP_BODY_BUFFER_CHUNKS", default = "1")]
    pub body_buffer_chunks: NonZeroUsize,
}

impl ConnectOptions {
    fn validate(&self) -> Result<()> {
        for (limit, name) in [
            (self.first_byte_timeout, "HTTP_FIRST_BYTE_TIMEOUT_MS"),
            (self.between_bytes_timeout, "HTTP_BETWEEN_BYTES_TIMEOUT_MS"),
        ] {
            ensure!(!limit.is_zero(), "{name} must be at least 1");
        }
        head_deadline(Duration::from_secs(self.connect_timeout.get()), self.first_byte_timeout)
            .context(
                "HTTP_CONNECT_TIMEOUT plus HTTP_FIRST_BYTE_TIMEOUT_MS exceeds the clock range",
            )?;
        deadline(self.between_bytes_timeout)
            .context("HTTP_BETWEEN_BYTES_TIMEOUT_MS exceeds the clock range")?;
        Ok(())
    }
}

/// Default implementation for `wasi:http`.
#[derive(Debug, Clone)]
pub struct HttpDefault {
    hooks: HttpHooks,
    ctx: WasiHttpCtx,
}

impl HttpBorrow for HttpDefault {
    fn as_view<'a>(
        &'a mut self, table: &'a mut ResourceTable, grants: &'a Arc<Grants>,
    ) -> WasiHttpCtxView<'a> {
        self.hooks.hold_to(grants);
        WasiHttpCtxView {
            hooks: &mut self.hooks,
            ctx: &mut self.ctx,
            table,
        }
    }
}

impl Connect for HttpDefault {
    type ConnectOptions = ConnectOptions;

    #[instrument]
    async fn connect_with(options: Self::ConnectOptions) -> Result<Self> {
        options.validate()?;
        let clients = Clients::new(Duration::from_secs(options.connect_timeout.get()), None)
            .context("building HTTP client")?;
        Ok(Self {
            hooks: HttpHooks {
                clients,
                held: Arc::default(),
                grants: Arc::new(Grants::all()),
                first_byte_timeout: options.first_byte_timeout,
                between_bytes_timeout: options.between_bytes_timeout,
                body_buffer_chunks: options.body_buffer_chunks,
            },
            ctx: WasiHttpCtx::default(),
        })
    }
}

// A clone serves one store, so `grants` are one guest's. Every clone shares
// `held`.
#[derive(Debug, Clone)]
struct HttpHooks {
    clients: Clients,
    held: Arc<Held>,
    grants: Arc<Grants>,
    first_byte_timeout: Duration,
    between_bytes_timeout: Duration,
    body_buffer_chunks: NonZeroUsize,
}

// One set of clients per guest's grants, each following redirects only to a
// host those grants reach. An entry is keyed by the address of the guest's
// `Arc`, and owns a copy of the grants, so it never keeps a guest's alive.
type Held = Mutex<Vec<(Weak<Grants>, Clients)>>;

impl HttpHooks {
    // `as_view` runs on every host call, and a store's grants are one `Arc`,
    // so the handle changes once per store
    fn hold_to(&mut self, grants: &Arc<Grants>) {
        if !Arc::ptr_eq(&self.grants, grants) {
            self.grants = Arc::clone(grants);
        }
    }

    // A held `Weak` keeps its allocation, so no other grants take the address
    // while the entry lives. The entries of dropped grants are pruned on
    // every lookup.
    fn clients(&self) -> reqwest::Result<Clients> {
        if self.grants.is_all() {
            return Ok(self.clients.clone());
        }
        let mut held = self.held.lock().expect("clients lock");
        held.retain(|(grants, _)| grants.strong_count() > 0);
        let key = Arc::as_ptr(&self.grants);
        if let Some((_, clients)) = held.iter().find(|(grants, _)| grants.as_ptr() == key) {
            return Ok(clients.clone());
        }
        let grants = Arc::new(Grants::clone(&self.grants));
        let clients = Clients::new(self.clients.connect_timeout, Some(grants))?;
        held.push((Arc::downgrade(&self.grants), clients.clone()));
        drop(held);
        Ok(clients)
    }
}

impl WasiHttpHooks for HttpHooks {
    // reqwest derives `Host` from the URL, and a guest can never supply one
    fn set_host_header(&mut self) -> bool {
        false
    }

    fn p3_outgoing_body_buffer_chunks(&mut self) -> usize {
        self.body_buffer_chunks.get()
    }

    fn send_request(
        &mut self, request: Request<WasiBody>, options: Option<RequestOptions>,
        fut: FutureResult<()>,
    ) -> Box<dyn Future<Output = Result<(Response<WasiBody>, FutureResult<()>), HttpError>> + Send>
    {
        let grants = Arc::clone(&self.grants);
        let clients = self.clients();

        // guest-supplied timeouts from `wasi:http/types.request-options`,
        // with the configured limits for the waits a request leaves unset
        let opt_connect = options.and_then(|o| o.connect_timeout);
        let first_byte =
            options.and_then(|o| o.first_byte_timeout).unwrap_or(self.first_byte_timeout);
        let between =
            options.and_then(|o| o.between_bytes_timeout).unwrap_or(self.between_bytes_timeout);

        Box::new(async move {
            let (mut parts, body) = request.into_parts();

            // the URL is parsed once, so the host and port checked are the ones dialled
            let url = reqwest::Url::parse(&parts.uri.to_string())
                .map_err(|_parse| HttpError::HttpRequestUriInvalid)?;
            if url.host_str().is_some_and(|host| !reaches(&grants, host, &url)) {
                return Err(HttpError::HttpRequestDenied);
            }

            let clients = clients.map_err(internal_err)?;
            let client = match parts.headers.remove("Client-Cert") {
                Some(encoded_cert) => {
                    tracing::debug!("using client certificate");
                    let encoded = encoded_cert.to_str().map_err(internal_err)?;
                    let bytes = Base64::decode_vec(encoded).map_err(internal_err)?;
                    client_cert::validate_bundle(&bytes).map_err(internal_err)?;
                    let identity = reqwest::Identity::from_pem(&bytes).map_err(internal_err)?;
                    clients.with_identity(opt_connect, identity).map_err(internal_err)?
                }
                None => clients.get(opt_connect).map_err(internal_err)?,
            };

            // stream the outbound body rather than hold it whole in host memory
            let body = reqwest::Body::wrap_stream(
                body.into_data_stream().map_err(|e| io::Error::other(e.to_string())),
            );

            // make request
            let send = client.request(parts.method, url).headers(parts.headers).body(body).send();

            // the first byte is awaited on top of the connect, which reqwest
            // bounds itself; the streamed body is paced by `between`
            let head = head_deadline(opt_connect.unwrap_or(clients.connect_timeout), first_byte)?;
            let resp = match tokio::time::timeout_at(head, send).await {
                Ok(result) => result.map_err(|e| reqwest_err(&e))?,
                Err(_elapsed) => return Err(HttpError::ConnectionReadTimeout),
            };

            // forbidden headers are stripped by the runtime before the guest sees them
            let converted: Response<reqwest::Body> = resp.into();
            let (parts, body) = converted.into_parts();
            let body = body.map_err(|e| reqwest_err(&e)).boxed_unsync();
            let body = Paced::new(body, between)?.boxed_unsync();
            let response = Response::from_parts(parts, body);

            Ok((response, fut))
        })
    }
}

// The shared client and the ones built for a guest's own `connect-timeout`,
// one per distinct value, so a guest that sets one on every request keeps a
// connection pool rather than opening a connection per request. A client is
// `Arc`-backed, so a clone per store shares the pools. Under `grants`, every
// client follows a redirect only to a host they reach.
#[derive(Debug, Clone)]
struct Clients {
    shared: reqwest::Client,
    connect_timeout: Duration,
    grants: Option<Arc<Grants>>,
    by_timeout: Arc<Mutex<Vec<(Duration, reqwest::Client)>>>,
}

impl Clients {
    // distinct guest `connect-timeout` values kept; past it a request builds its own
    const CAP: usize = 8;

    fn new(connect_timeout: Duration, grants: Option<Arc<Grants>>) -> reqwest::Result<Self> {
        Ok(Self {
            shared: Self::builder(connect_timeout, grants.as_ref()).build()?,
            connect_timeout,
            grants,
            by_timeout: Arc::default(),
        })
    }

    // what every client starts from, so one built for a request differs from
    // the shared one only in what the request asked for
    fn builder(connect_timeout: Duration, grants: Option<&Arc<Grants>>) -> reqwest::ClientBuilder {
        let builder = reqwest::Client::builder().connect_timeout(connect_timeout);
        match grants {
            Some(grants) => builder.redirect(held_redirects(Arc::clone(grants))),
            None => builder,
        }
    }

    // the client for a request's `connect-timeout`: the shared one when the
    // request sets none, or the configured value
    fn get(&self, connect_timeout: Option<Duration>) -> reqwest::Result<reqwest::Client> {
        let Some(timeout) = connect_timeout.filter(|timeout| *timeout != self.connect_timeout)
        else {
            return Ok(self.shared.clone());
        };

        let mut by_timeout = self.by_timeout.lock().expect("clients lock");
        if let Some((_, client)) = by_timeout.iter().find(|(kept, _)| *kept == timeout) {
            return Ok(client.clone());
        }
        let client = Self::builder(timeout, self.grants.as_ref()).build()?;
        if by_timeout.len() < Self::CAP {
            by_timeout.push((timeout, client.clone()));
        }
        drop(by_timeout);
        Ok(client)
    }

    // a client of the request's own: the identity is part of the TLS configuration
    fn with_identity(
        &self, connect_timeout: Option<Duration>, identity: reqwest::Identity,
    ) -> reqwest::Result<reqwest::Client> {
        let connect_timeout = connect_timeout.unwrap_or(self.connect_timeout);
        Self::builder(connect_timeout, self.grants.as_ref()).identity(identity).build()
    }
}

// reqwest's default policy past the host check, so its ten-hop limit holds
fn held_redirects(grants: Arc<Grants>) -> redirect::Policy {
    redirect::Policy::custom(move |attempt| {
        let url = attempt.url();
        let host = url.host_str().unwrap_or_default();
        if reaches(&grants, host, url) {
            redirect::Policy::default().redirect(attempt)
        } else {
            let destination = url
                .port_or_known_default()
                .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
            attempt.error(RedirectDenied(destination))
        }
    })
}

// The port is the URL's, else its scheme's default.
fn reaches(grants: &Grants, host: &str, url: &reqwest::Url) -> bool {
    url.port_or_known_default()
        .map_or_else(|| grants.allows_host(host), |port| grants.allows_host_port(host, port))
}

#[derive(Debug, thiserror::Error)]
#[error("a redirect to `{0}` is a destination the guest's grants do not reach")]
struct RedirectDenied(String);

// A response body held to its between-bytes limit: the deadline
// restarts at every frame, and a body silent past it fails as a read timeout.
struct Paced {
    inner: WasiBody,
    between: Duration,
    deadline: Pin<Box<Sleep>>,
}

impl Paced {
    fn new(inner: WasiBody, between: Duration) -> Result<Self, HttpError> {
        Ok(Self {
            inner,
            between,
            deadline: Box::pin(tokio::time::sleep_until(deadline(between)?)),
        })
    }
}

impl Body for Paced {
    type Data = Bytes;
    type Error = HttpError;

    fn poll_frame(
        self: Pin<&mut Self>, cx: &mut task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, HttpError>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                this.deadline.as_mut().reset(deadline(this.between)?);
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Pending => {
                ready!(this.deadline.as_mut().poll(cx));
                Poll::Ready(Some(Err(HttpError::ConnectionReadTimeout)))
            }
            done @ Poll::Ready(_) => done,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

fn head_deadline(connect: Duration, first_byte: Duration) -> Result<Instant, HttpError> {
    deadline(connect.saturating_add(first_byte))
}

fn deadline(after: Duration) -> Result<Instant, HttpError> {
    Instant::now().checked_add(after).ok_or(HttpError::ConfigurationError)
}

fn internal_err(e: impl Display) -> HttpError {
    HttpError::InternalError(Some(e.to_string()))
}

// reqwest reports one error whose source chain holds the cause, so the phase
// is read off the chain: a connect or TLS failure hands its io error on to
// wasmtime's own classification (dns, unreachable, timed out, terminated,
// ...) rather than flattening every connection failure to `connection-refused`
fn reqwest_err(e: &reqwest::Error) -> HttpError {
    if e.is_redirect() && cause::<RedirectDenied>(e).is_some() {
        return HttpError::HttpRequestDenied;
    }
    if e.is_timeout() {
        return if e.is_connect() {
            HttpError::ConnectionTimeout
        } else {
            HttpError::ConnectionReadTimeout
        };
    }
    if e.is_connect() {
        return cause::<io::Error>(e).map_or(HttpError::ConnectionRefused, connect_err);
    }
    if e.is_builder() {
        return HttpError::HttpRequestUriInvalid;
    }
    match cause::<hyper::Error>(e) {
        Some(hyper) if hyper.is_incomplete_message() => HttpError::HttpResponseIncomplete,
        Some(_) => HttpError::HttpProtocolError,
        None => internal_err(e),
    }
}

// the first `T` on the chain: reqwest wraps hyper-util's connect error, whose
// source is the resolver's or the socket's io error, or the TLS handshake's,
// and hyper's own error for a failure once connected
fn cause<'a, T: Error + 'static>(e: &'a (dyn Error + 'static)) -> Option<&'a T> {
    let mut cause = Some(e);
    while let Some(err) = cause {
        if let Some(found) = err.downcast_ref::<T>() {
            return Some(found);
        }
        cause = err.source();
    }
    None
}

fn connect_err(io: &io::Error) -> HttpError {
    let Some(handshake) = io.get_ref().and_then(|inner| inner.downcast_ref::<io::Error>()) else {
        return HttpError::Connect(io_copy(io));
    };
    match handshake.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(_)) => HttpError::TlsCertificateError,
        Some(rustls::Error::AlertReceived(alert)) => HttpError::TlsAlertReceived {
            alert_id: Some(u8::from(*alert)),
            alert_message: None,
        },
        _ => HttpError::Tls(io_copy(handshake)),
    }
}

fn io_copy(io: &io::Error) -> io::Error {
    io.raw_os_error()
        .map_or_else(|| io::Error::new(io.kind(), io.to_string()), io::Error::from_raw_os_error)
}
