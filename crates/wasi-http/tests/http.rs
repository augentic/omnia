//! End-to-end tests for `wasi:http`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime. Outgoing
//! scenarios are command guests against a test-owned loopback origin; the
//! incoming scenarios are handler guests driven in-process through
//! [`HttpHandler`], bypassing the socket, but for a stop mid-request and the
//! limits on connections, which [`HttpHandler::serve`] serves on a loopback
//! listener. The guest asserts
//! what it observes across the boundary (and traps on failure); the host side
//! asserts what reached the origin and what the handler answered.

#![cfg(not(target_arch = "wasm32"))]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64ct::{Base64, Encoding};
use bytes::Bytes;
use futures::future::BoxFuture;
use http::header::{
    AUTHORIZATION, CONTENT_TYPE, COOKIE, FORWARDED, HOST, LOCATION, RETRY_AFTER, SET_COOKIE,
};
use http::{HeaderMap, Method, Request, Response, StatusCode, Version};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioExecutor;
use omnia::{
    AcquireError, ExitStatus, Grants, GuestEntry, GuestId, LevelFilter, RegistrySource, Runtime,
    RuntimeOptions,
};
use omnia_test::host::{Backends, Captured, Deployment, Metrics, Run};
use omnia_wasi_config::WasiConfig;
use omnia_wasi_http::{ConnectOptions, HttpHandler, ServerOptions, WasiHttp};
use omnia_wasi_otel::WasiOtel;
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, date_time_ymd,
};
use rustls::pki_types::PrivateKeyDer;
use rustls::{ServerConfig, ServerConnection};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use wasmtime_wasi_http::io::TokioIo;

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_http!();

const BODY: &[u8] = b"hello from origin";

// one request as the origin saw it
#[derive(Clone, Debug)]
struct Hit {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

// a loopback origin answering every request with `200`, a marker header, and
// the request's own body where it has one or `BODY` where not, honouring
// nothing conditional, and recording each hit; `/redirect?to=<url>` alone is
// answered `303` to `<url>`, the status a client follows whatever the body
#[derive(Clone, Debug, Default)]
struct Origin {
    hits: Arc<Mutex<Vec<Hit>>>,
}

impl Origin {
    // serves on an ephemeral port for the life of the test runtime; returns the base url
    async fn serve() -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binding loopback");
        let addr = listener.local_addr().expect("listener address");
        let origin = Self::default();

        let accepting = origin.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let origin = accepting.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let origin = origin.clone();
                        async move { Ok::<_, Infallible>(origin.answer(request).await) }
                    });
                    let _ =
                        http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });

        (origin, format!("http://{addr}"))
    }

    async fn answer(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let (parts, body) = request.into_parts();
        let body = body.collect().await.expect("the request body streams").to_bytes();
        let location = match (parts.uri.path(), parts.uri.query()) {
            ("/redirect", Some(query)) => query.strip_prefix("to=").map(str::to_owned),
            _ => None,
        };
        self.hits.lock().expect("hits lock").push(Hit {
            method: parts.method,
            path: parts.uri.path().to_owned(),
            headers: parts.headers,
            body: body.clone(),
        });
        if let Some(location) = location {
            return Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(LOCATION, location)
                .body(Full::default())
                .expect("origin redirect");
        }
        let reply = if body.is_empty() { Bytes::from_static(BODY) } else { body };
        Response::builder()
            .header("x-mock", "origin")
            .body(Full::new(reply))
            .expect("origin response")
    }

    fn hits(&self) -> Vec<Hit> {
        self.hits.lock().expect("hits lock").clone()
    }
}

async fn run_guest(wasm: &str, backends: Backends) {
    run_deployment(Deployment::new().guest("guest", wasm), backends).await;
}

async fn run_deployment(deployment: Deployment, backends: Backends) {
    let status = deployment.run(backends, link).await.expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the guest's assertions held");
}

// `run_deployment` with the guest's streams and the host's logs captured
async fn run_captured(deployment: Deployment, backends: Backends) -> Run {
    let captured = deployment.captured();
    let run = captured
        .run(backends, link)
        .await
        .unwrap_or_else(|error| panic!("guest runs: {error:#}\n{}", captured.stderr()));
    assert_eq!(run.status, ExitStatus::SUCCESS, "the guest's assertions held: {}", run.stderr);
    run
}

// linked by hand: the guest reads the origin from `omnia:config`
fn link(deployment: &mut omnia::Deployment<Backends>) -> anyhow::Result<()> {
    deployment.host::<WasiHttp>()?;
    deployment.host::<WasiConfig>()?;
    deployment.host::<WasiOtel>()?;
    Ok(())
}

// The origin listens on `127.0.0.1`, so one origin answers both names the
// guest uses, and a refusal shows as a hit that never arrives. `*` reaches
// every host name, and no more of the address than `localhost` alone does.
#[tokio::test]
async fn http_outgoing_hosts() {
    for hosts in ["localhost", "*"] {
        let (origin, url) = Origin::serve().await;
        let (_, port) = url.rsplit_once(':').expect("the origin's port");
        let backends = Backends::defaults().await.config([("PORT", port.to_owned())]);
        let grants = Grants::none().hosts([hosts]).interfaces(["*"]);

        let guest =
            GuestEntry::new("guest", test_programs::HTTP_OUTGOING_HOSTS).command().grants(grants);
        run_deployment(Deployment::new().entry(guest), backends).await;

        // the address, however spelled, and the hop to it were refused before
        // any connection
        let hits = origin.hits();
        let paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(paths, ["/resource", "/redirect", "/resource", "/redirect"], "under `{hosts}`");
    }
}

// rcgen's defaults: no EKU, no key usage, no basic constraints
fn cert_params(configure: impl FnOnce(&mut CertificateParams)) -> CertificateParams {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("parameters");
    configure(&mut params);
    params
}

fn client_auth(params: &mut CertificateParams) {
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
}

// a throwaway self-signed certificate then its PKCS#8 key, minted per run so
// no private key is ever checked in
fn client_cert(configure: impl FnOnce(&mut CertificateParams)) -> String {
    let key = KeyPair::generate().expect("key pair");
    let certificate = cert_params(configure).self_signed(&key).expect("certificate");
    Base64::encode_string(format!("{}{}", certificate.pem(), key.serialize_pem()).as_bytes())
}

// a client-auth leaf, then the CA that signed it, then the leaf's key; the CA
// lacks `clientAuth`, which only matters if it is mistaken for the identity
fn client_cert_chain() -> String {
    let ca_key = KeyPair::generate().expect("CA key pair");
    let ca_params = cert_params(|params| {
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    });
    let ca = ca_params.self_signed(&ca_key).expect("CA certificate");

    let leaf_key = KeyPair::generate().expect("leaf key pair");
    let leaf = cert_params(client_auth)
        .signed_by(&leaf_key, &Issuer::from_params(&ca_params, &ca_key))
        .expect("leaf certificate");

    let bundle = format!("{}{}{}", leaf.pem(), ca.pem(), leaf_key.serialize_pem());
    Base64::encode_string(bundle.as_bytes())
}

#[tokio::test]
async fn http_outgoing_client_cert() {
    let (origin, url) = Origin::serve().await;
    let backends = Backends::defaults().await.config([
        ("ORIGIN", url),
        ("CLIENT_CERT_OK", client_cert(client_auth)),
        ("CLIENT_CERT_NO_EKU", client_cert(|_| {})),
        ("CLIENT_CERT_CHAIN", client_cert_chain()),
        (
            "CLIENT_CERT_SERVER",
            client_cert(|params| {
                params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
                params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            }),
        ),
        (
            "CLIENT_CERT_CA",
            client_cert(|params| params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained)),
        ),
        (
            "CLIENT_CERT_KEY_ENCIPHERMENT",
            client_cert(|params| params.key_usages = vec![KeyUsagePurpose::KeyEncipherment]),
        ),
        (
            "CLIENT_CERT_EXPIRED",
            client_cert(|params| {
                params.not_before = date_time_ymd(2020, 1, 1);
                params.not_after = date_time_ymd(2021, 1, 1);
            }),
        ),
        (
            "CLIENT_CERT_NOT_YET_VALID",
            client_cert(|params| {
                params.not_before = date_time_ymd(2100, 1, 1);
                params.not_after = date_time_ymd(2101, 1, 1);
            }),
        ),
    ]);

    run_guest(test_programs::HTTP_OUTGOING_CLIENT_CERT, backends).await;

    // only the accepted bundles reached the origin, and none left the host
    let hits = origin.hits();
    let paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(paths, ["/mtls", "/no-eku", "/chain"]);
    for hit in &hits {
        assert!(hit.headers.get("client-cert").is_none(), "Client-Cert header stripped");
    }
}

// a loopback TLS origin presenting a self-signed certificate no root trusts,
// counting the handshakes it is offered; none completes, so it serves nothing
#[derive(Clone, Debug, Default)]
struct UntrustedOrigin {
    handshakes: Arc<AtomicUsize>,
}

impl UntrustedOrigin {
    // each handshake blocks a worker thread, since the client walks away
    // mid-handshake; the accept loop goes with the test runtime
    async fn serve() -> (Self, String) {
        let key = KeyPair::generate().expect("key pair");
        let params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).expect("parameters");
        let certificate = params.self_signed(&key).expect("certificate");
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .expect("server config");
        let config = Arc::new(config);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binding loopback");
        let addr = listener.local_addr().expect("listener address");
        let origin = Self::default();

        let accepting = origin.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                accepting.handshakes.fetch_add(1, Ordering::SeqCst);
                let config = Arc::clone(&config);
                tokio::task::spawn_blocking(move || {
                    let mut stream = stream.into_std().expect("std stream");
                    stream.set_nonblocking(false).expect("blocking stream");
                    let mut connection = ServerConnection::new(config).expect("server connection");
                    let _ = connection.complete_io(&mut stream);
                });
            }
        });

        (origin, format!("https://{addr}"))
    }

    fn handshakes(&self) -> usize {
        self.handshakes.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn http_outgoing_tls() {
    let (origin, url) = UntrustedOrigin::serve().await;
    let backends = Backends::defaults().await.config([("ORIGIN", url)]);

    run_guest(test_programs::HTTP_OUTGOING_TLS, backends).await;

    // the code came out of a real handshake the origin saw, not a failure before one
    assert_eq!(origin.handshakes(), 1);
}

// a loopback origin that reads a request's head and then stalls: `/head` is
// never answered, `/body` is answered with a body that stops short of its
// declared length; either way the connection is held until the client hangs up
#[derive(Clone, Debug, Default)]
struct StallingOrigin {
    accepted: Arc<AtomicUsize>,
}

impl StallingOrigin {
    async fn serve() -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binding loopback");
        let addr = listener.local_addr().expect("listener address");
        let origin = Self::default();

        let accepting = origin.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                accepting.accepted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(Self::stall(stream));
            }
        });

        (origin, format!("http://{addr}"))
    }

    async fn stall(mut stream: TcpStream) {
        let mut head = Vec::new();
        let mut chunk = [0u8; 1024];
        while !head.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => head.extend_from_slice(&chunk[..n]),
            }
        }

        if head.starts_with(b"GET /body ") {
            let _ =
                stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 32\r\n\r\n12345678").await;
        }

        // the client hanging up is the only way out
        while matches!(stream.read(&mut chunk).await, Ok(n) if n > 0) {}
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn http_outgoing_timeout() {
    let (origin, url) = StallingOrigin::serve().await;
    let backends = Backends::defaults().await.config([("ORIGIN", url)]);

    run_guest(test_programs::HTTP_OUTGOING_TIMEOUT, backends).await;

    // both timeouts fired on a connection the origin held, not before one was made
    assert_eq!(origin.accepted(), 2);
}

#[tokio::test]
async fn http_builder() {
    let (origin, url) = Origin::serve().await;
    let (stalling, stalling_url) = StallingOrigin::serve().await;
    let backends = Backends::defaults().await.config([("ORIGIN", url), ("STALLING", stalling_url)]);
    let deployment =
        Deployment::new().guest("guest", test_programs::HTTP_BUILDER).level(LevelFilter::TRACE);

    let run = run_captured(deployment, backends).await;

    // the sent request carried the guest's header, and the post arrived as
    // built: its method, credentials, content type, and body
    let hits = origin.hits();
    let paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(paths, ["/resource", "/orders", "/resource"]);
    assert_eq!(hits[0].headers.get("x-probe").and_then(|v| v.to_str().ok()), Some("1"));
    let posted = &hits[1];
    assert_eq!(posted.method, Method::POST);
    assert_eq!(posted.headers[AUTHORIZATION], "Bearer t0ken");
    assert_eq!(posted.headers["x-api-key"], "key-secret-marker");
    assert_eq!(posted.headers[CONTENT_TYPE], "application/json");
    let body: Value = serde_json::from_slice(&posted.body).expect("a JSON body");
    assert_eq!(body, json!({ "sku": "a-1", "quantity": 2, "coupon": "coupon-secret-marker" }));

    // the timeout fired on a connection the origin held, not before one was made
    assert_eq!(stalling.accepted(), 1);

    // both sides' logs were captured, the guest's at trace, and neither holds a
    // credential, the token in the query, or the echoed body
    assert!(run.stderr.contains("sending request"), "the guest's logs: {}", run.stderr);
    assert!(run.logs.contains("wasi:cli/run exited"), "the host's logs: {}", run.logs);
    for marker in ["t0ken", "key-secret-marker", "query-secret-marker", "coupon-secret-marker"] {
        assert!(!run.stderr.contains(marker), "`{marker}` reached the guest's logs");
        assert!(!run.logs.contains(marker), "`{marker}` reached the host's logs");
    }
}

#[tokio::test]
async fn http_incoming_echo() {
    const GUEST_TIMEOUT: Duration = Duration::from_secs(30);

    // no `wasi:cli/run` to drive: boot, then dispatch through the in-process handler
    let guest = std::fs::read(test_programs::HTTP_INCOMING_ECHO).expect("guest bytes");
    // declared from a path that does not exist, so it loads (and fails) at first use
    let absent = std::env::temp_dir().join("omnia-http-absent-guest.wasm");
    let captured = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/echo"))
        .entry(GuestEntry::new("absent", absent).route_http("/echo/absent"))
        .guest_timeout(GUEST_TIMEOUT)
        .level(LevelFilter::TRACE)
        .captured();
    let runtime = captured
        .deployment()
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");

    // get: the message is the query parameter; the request id comes back from
    // the metadata, and the host's deadline replaces the one the client sent
    let request = Request::get("/echo?message=hi")
        .header(HOST, "echo.test")
        .header("x-request-id", "req-get")
        .header("x-deadline", "1")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let earliest = epoch_millis(SystemTime::now() + GUEST_TIMEOUT);
    let response = handler.handle(request).await.expect("handled");
    let latest = epoch_millis(SystemTime::now() + GUEST_TIMEOUT);
    assert_eq!(response.status(), StatusCode::OK);
    let (echo, deadline) = echoed(response).await;
    assert_eq!(echo, json!({ "message": "hi", "request_id": "req-get" }));
    assert!(
        deadline.is_some_and(|deadline| (earliest..=latest).contains(&deadline)),
        "{deadline:?}"
    );

    // post: the message is the json body
    let request = Request::post("/echo")
        .header(HOST, "echo.test")
        .header(CONTENT_TYPE, "application/json")
        .header("x-request-id", "req-post")
        .body(Full::new(Bytes::from_static(br#"{"message":"posted"}"#)))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(echoed(response).await.0, json!({ "message": "posted", "request_id": "req-post" }));

    // http/2: authority and scheme arrive on the request URI with no `Host` header
    let request = Request::get("http://echo.test/echo?message=h2")
        .version(Version::HTTP_2)
        .header("x-request-id", "req-h2")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(echoed(response).await.0, json!({ "message": "h2", "request_id": "req-h2" }));

    // behind a proxy: a `Forwarded` element that names no host keeps the `Host`
    let request = Request::get("/echo?message=proxied")
        .header(HOST, "echo.test")
        .header(FORWARDED, "for=192.0.2.60")
        .header("x-request-id", "req-fwd")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(echoed(response).await.0, json!({ "message": "proxied", "request_id": "req-fwd" }));

    // credentials: a token in the query and credential headers in, and the
    // guest's session cookie out, each logged by neither the host nor the guest
    echo_credentials(&captured, &handler).await;

    // a malformed request target is refused before any guest is built
    let echo = || Request::get("/echo").header(HOST, "echo.test");
    for (case, request) in [
        ("two hosts", echo().header(HOST, "other.test")),
        ("userinfo", Request::get("/echo").header(HOST, "user@echo.test")),
        ("named port", Request::get("/echo").header(HOST, "echo.test:http")),
        ("absolute form, no host", Request::get("http://echo.test/echo")),
        ("http/2 mismatch", echo().uri("http://other.test/echo").version(Version::HTTP_2)),
        ("forwarded userinfo", echo().header(FORWARDED, "host=user@echo.test")),
        ("no authority", Request::get("/echo")),
    ] {
        let built = runtime.stores_built();
        let request = request.body(Full::new(Bytes::new())).expect("request");
        let response = handler.handle(request).await.expect("handled");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{case}");
        assert_eq!(runtime.stores_built(), built, "{case}");
    }

    // the declared routes drive the trigger: the longest prefix wins, matched
    // by whole segment, so `/echo/absentee` runs the echo guest (which has no
    // such route) and a path beside both is a miss that runs nothing
    for (path, status, ran) in [
        ("/echo/absent", StatusCode::INTERNAL_SERVER_ERROR, false),
        ("/echo/absent/x", StatusCode::INTERNAL_SERVER_ERROR, false),
        ("/echo/absentee", StatusCode::NOT_FOUND, true),
        ("/other", StatusCode::NOT_FOUND, false),
    ] {
        let built = runtime.stores_built();
        let request = Request::get(path)
            .header(HOST, "echo.test")
            .body(Full::new(Bytes::new()))
            .expect("request");
        let response = handler.handle(request).await.expect("handled");
        assert_eq!(response.status(), status, "{path}");
        assert_eq!(runtime.stores_built() > built, ran, "{path}");
    }

    runtime.shutdown();
}

async fn echo_credentials(captured: &Captured, handler: &HttpHandler<Backends>) {
    let request = Request::get("/echo?message=hi&token=query-secret-marker")
        .header(HOST, "echo.test")
        .header(AUTHORIZATION, "Bearer auth-secret-marker")
        .header(COOKIE, "session=cookie-secret-marker")
        .header("x-request-id", "req-creds")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let response = captured.record(handler.handle(request)).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[SET_COOKIE], "session=session-secret-marker");
    assert_eq!(echoed(response).await.0, json!({ "message": "hi", "request_id": "req-creds" }));

    let (logs, stderr) = (captured.logs(), captured.stderr());
    assert!(logs.contains("handling request"), "the host's logs: {logs}");
    assert!(stderr.contains("serving request"), "the guest's logs: {stderr}");
    for marker in [
        "query-secret-marker",
        "auth-secret-marker",
        "cookie-secret-marker",
        "session-secret-marker",
    ] {
        assert!(!logs.contains(marker), "`{marker}` reached the host's logs");
        assert!(!stderr.contains(marker), "`{marker}` reached the guest's logs");
    }
}

// The guest's route covers the health path, and the probe names no host, so
// only a probe answered before the request is checked or routed is a `200`.
#[tokio::test]
async fn health_path() {
    let guest = std::fs::read(test_programs::HTTP_INCOMING_ECHO).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/echo"))
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");

    // a health path that is not a request path is refused
    let options = ServerOptions {
        health_path: Some("healthz".into()),
        ..ServerOptions::default()
    };
    let Err(error) = HttpHandler::with_options(&runtime, options) else {
        panic!("a relative health path is refused");
    };
    let detail = format!("{error:#}");
    assert!(detail.contains("HTTP_HEALTH_PATH"), "{detail}");

    let options = ServerOptions {
        health_path: Some("/echo/health".into()),
        ..ServerOptions::default()
    };
    let handler = HttpHandler::with_options(&runtime, options)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");

    // the probe builds no store
    let built = runtime.stores_built();
    let request = Request::get("/echo/health").body(Full::new(Bytes::new())).expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(runtime.stores_built(), built);

    // a path below it is the guest's, which has no such route
    let request = Request::get("/echo/health/x")
        .header(HOST, "echo.test")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(runtime.stores_built() > built);

    runtime.shutdown();
}

// A request holds its slot until hyper has its body, so a response whose body
// is unread fills a gate of one.
#[tokio::test]
async fn full_gate() {
    let metrics = Metrics::install();
    let guest = std::fs::read(test_programs::HTTP_INCOMING_ECHO).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/echo"))
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(1),
            ..RuntimeOptions::default()
        })
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let options = ServerOptions {
        health_path: Some("/healthz".into()),
        ..ServerOptions::default()
    };
    let handler = HttpHandler::with_options(&runtime, options)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");
    let echo = |message: &str| {
        Request::get(format!("/echo?message={message}"))
            .header(HOST, "echo.test")
            .body(Full::new(Bytes::new()))
            .expect("request")
    };

    // a served request whose body is unread holds the only slot
    let held = handler.handle(echo("held")).await.expect("handled");
    assert_eq!(held.status(), StatusCode::OK);
    assert_eq!(runtime.invocations().in_flight, 1);

    // the next request is refused before a store is built
    let built = runtime.stores_built();
    let refused = handler.handle(echo("refused")).await.expect("handled");
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.headers()[RETRY_AFTER], "1");
    assert_eq!(runtime.stores_built(), built);

    // the refusal counts as refused under its trigger, never as a failure
    assert_eq!(metrics.count_with("invocations_refused", "trigger", "http"), 1);
    assert_eq!(metrics.count("processing_errors"), 0);

    // the probe takes no slot
    let probe = Request::get("/healthz").body(Full::new(Bytes::new())).expect("request");
    let response = handler.handle(probe).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(runtime.stores_built(), built);

    // reading the body frees the slot, and the next request is served
    assert_eq!(echoed(held).await.0["message"], "held");
    let guest = runtime.guest(&GuestId::from("guest")).await.expect("the guest loads");
    let freed = tokio::time::timeout(Duration::from_secs(10), runtime.lease(guest))
        .await
        .expect("the slot frees once the body is read");
    drop(freed);
    let served = handler.handle(echo("served")).await.expect("handled");
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(echoed(served).await.0["message"], "served");

    runtime.shutdown();
}

// The pool holds no linear memory, so every request the gate admits finds the
// pool full.
#[tokio::test]
async fn full_pool() {
    let metrics = Metrics::install();
    let guest = std::fs::read(test_programs::HTTP_INCOMING_ECHO).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/echo"))
        .options(RuntimeOptions {
            pool_total_memories: Some(0),
            ..RuntimeOptions::default()
        })
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");

    let built = runtime.stores_built();
    let request = Request::get("/echo?message=refused")
        .header(HOST, "echo.test")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[RETRY_AFTER], "1");

    // the gate admitted the request, and its slot is free again
    assert!(runtime.stores_built() > built);
    assert_eq!(runtime.invocations().in_flight, 0);

    // a full pool counts as a failure, never as a refusal
    assert_eq!(metrics.count("processing_errors"), 1);
    assert_eq!(metrics.count("invocations_refused"), 0);

    runtime.shutdown();
}

#[tokio::test]
async fn http_incoming_stream() {
    const STREAM_TIMEOUT: Duration = Duration::from_millis(200);

    let guest = std::fs::read(test_programs::HTTP_INCOMING_STREAM).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/stream"))
        .options(RuntimeOptions {
            http_stream_timeout: Some(STREAM_TIMEOUT),
            ..RuntimeOptions::default()
        })
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");

    // a guest that traps mid-body fails the body, rather than ending it clean
    let request = Request::get("/stream/trap")
        .header(HOST, "stream.test")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    let (chunks, error) = drain(response).await;
    assert_eq!(chunks.concat(), b"partial");
    assert!(error.is_some(), "the trap fails the body");

    // a body still streaming at the cap is cut short, and fails the same way
    let request = Request::get("/stream/endless")
        .header(HOST, "stream.test")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let started = Instant::now();
    let response = handler.handle(request).await.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    let (chunks, error) = drain(response).await;
    assert!(started.elapsed() >= STREAM_TIMEOUT, "cut at {:?}", started.elapsed());
    assert!(chunks.len() > 1, "{} chunks before the cut", chunks.len());
    assert!(error.is_some(), "the cut fails the body");

    runtime.shutdown();
}

// The guest never answers, so only a dropped request or the guest timeout
// frees the slot it holds, and a gate of one shows when.
#[tokio::test]
async fn stalled_guest() {
    const GUEST_TIMEOUT: Duration = Duration::from_secs(1);

    let metrics = Metrics::install();
    let guest = std::fs::read(test_programs::HTTP_INCOMING_STREAM).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/stream"))
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(1),
            ..RuntimeOptions::default()
        })
        .guest_timeout(GUEST_TIMEOUT)
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");
    let guest = runtime.guest(&GuestId::from("guest")).await.expect("the guest loads");
    let stall = || {
        Request::get("/stream/stall")
            .header(HOST, "stream.test")
            .body(Full::new(Bytes::new()))
            .expect("request")
    };

    // a request dropped before its head frees the slot well inside the timeout
    let dropped = tokio::time::timeout(Duration::from_millis(200), handler.handle(stall())).await;
    assert!(dropped.is_err(), "the guest never answers");
    let freed = tokio::time::timeout(GUEST_TIMEOUT / 2, runtime.lease(Arc::clone(&guest)))
        .await
        .expect("the slot frees once the request is dropped");
    drop(freed);

    // a request left waiting is answered `500` at the timeout, and frees the slot
    let started = Instant::now();
    let response = handler.handle(stall()).await.expect("handled");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(started.elapsed() >= GUEST_TIMEOUT, "answered at {:?}", started.elapsed());
    let freed = tokio::time::timeout(Duration::from_secs(10), runtime.lease(guest))
        .await
        .expect("the slot frees once the guest times out");
    drop(freed);

    // the timeout counts as a failure, and the dropped request counts nothing
    assert_eq!(metrics.count("processing_errors"), 1);
    assert_eq!(metrics.count("invocations_refused"), 0);

    runtime.shutdown();
}

// The stop lands while the guest pauses over `/stream/slow`. The request it
// has read is still answered, a connection made after the stop is refused,
// and `serve` returns once the connection closes.
#[tokio::test]
async fn stop_in_flight() {
    let guest = std::fs::read(test_programs::HTTP_INCOMING_STREAM).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/stream"))
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("binding loopback");
    let addr = listener.local_addr().expect("listener address");
    let built = runtime.stores_built();
    let serving = tokio::spawn(async move { handler.serve(listener).await });

    let mut client = TcpStream::connect(addr).await.expect("the server accepts");
    client
        .write_all(b"GET /stream/slow HTTP/1.1\r\nhost: stream.test\r\n\r\n")
        .await
        .expect("the request is sent");
    in_flight(&runtime).await;
    runtime.stop();

    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(10), client.read_to_string(&mut response))
        .await
        .expect("the connection closes")
        .expect("the response reads");
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\nslow"), "{response}");

    assert!(TcpStream::connect(addr).await.is_err(), "a connection after the stop is refused");
    serving.await.expect("the server task joins").expect("a stopped server returns Ok");
    assert_eq!(runtime.stores_built(), built + 1);

    runtime.shutdown();
}

// resolves once an invocation holds a slot of the concurrency gate
async fn in_flight(runtime: &Runtime<Backends>) {
    let held = async {
        while runtime.invocations().in_flight == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), held).await.expect("an invocation takes a slot");
}

// Connections that send nothing, drip an HTTP/1.1 head, or open HTTP/2 and
// ask for nothing are closed at the header limit without an answer. The
// HTTP/2 connection reads the server's own settings first.
#[tokio::test]
async fn slow_client() {
    const HEADER_TIMEOUT: Duration = Duration::from_millis(300);

    let options = ServerOptions {
        header_timeout: HEADER_TIMEOUT,
        ..ServerOptions::default()
    };
    let (runtime, addr) = serve_stream(options, None).await;

    let silent = async {
        let started = Instant::now();
        let mut stream = TcpStream::connect(addr).await.expect("the server accepts");
        let read = read_to_close(&mut stream).await;
        (started.elapsed(), read)
    };
    let dripping = async {
        let started = Instant::now();
        let stream = TcpStream::connect(addr).await.expect("the server accepts");
        let (mut reader, mut writer) = stream.into_split();
        let drip = async {
            for byte in b"GET /stream/slow HTTP/1.1\r\nhost: stream.test\r\n\r\n" {
                if writer.write_all(&[*byte]).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let closed = async {
            let read = read_to_close(&mut reader).await;
            (started.elapsed(), read)
        };
        tokio::join!(drip, closed).1
    };
    let http2 = async {
        let started = Instant::now();
        let mut stream = TcpStream::connect(addr).await.expect("the server accepts");
        stream.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await.expect("the preface is sent");
        stream.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.expect("the settings are sent");
        read_to_close(&mut stream).await;
        started.elapsed()
    };
    let (silent, dripping, http2) = tokio::join!(silent, dripping, http2);

    for (client, (closed, read)) in [("silent", silent), ("dripping", dripping)] {
        assert!(closed >= HEADER_TIMEOUT, "{client} closed at {closed:?}");
        assert_eq!(read, 0, "{client} is not answered");
    }
    assert!(http2 >= HEADER_TIMEOUT, "HTTP/2 closed at {http2:?}");

    runtime.shutdown();
}

// boots the `/stream` guest under a gate of `slots`, and serves it on a
// loopback listener under `options` until the runtime stops
async fn serve_stream(
    options: ServerOptions, slots: Option<u32>,
) -> (Runtime<Backends>, SocketAddr) {
    let guest = std::fs::read(test_programs::HTTP_INCOMING_STREAM).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/stream"))
        .options(RuntimeOptions {
            max_concurrent_invocations: slots,
            ..RuntimeOptions::default()
        })
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::with_options(&runtime, options)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("binding loopback");
    let addr = listener.local_addr().expect("listener address");
    tokio::spawn(async move { handler.serve(listener).await });
    (runtime, addr)
}

// reads `stream` until the server closes it, by an end or a reset, and counts
// the bytes it read
async fn read_to_close(stream: &mut (impl AsyncRead + Unpin)) -> usize {
    let mut buf = vec![0; 64 * 1024];
    let mut read = 0;
    let closed = async {
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => read += n,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), closed)
        .await
        .expect("the server closes the connection");
    read
}

// An HTTP/1.1 and an HTTP/2 connection each serve one request, then sit
// quiet. The header limit no longer applies, and the idle limit closes both.
#[tokio::test]
async fn idle_connection() {
    const HEADER_TIMEOUT: Duration = Duration::from_millis(300);
    const IDLE_TIMEOUT: Duration = Duration::from_millis(1500);

    let options = ServerOptions {
        header_timeout: HEADER_TIMEOUT,
        idle_timeout: IDLE_TIMEOUT,
        ..ServerOptions::default()
    };
    let (runtime, addr) = serve_stream(options, None).await;

    let http1 = async {
        let (mut sender, conn) = http1_client(addr).await;
        let sent = Instant::now();
        assert_eq!(fetch(&mut sender, "/stream/slow").await, "slow");
        let closed = closed_after(sent, conn, HEADER_TIMEOUT).await;
        drop(sender);
        closed
    };
    let http2 = async {
        let stream = TcpStream::connect(addr).await.expect("the server accepts");
        let (mut sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .expect("the HTTP/2 handshake");
        let conn = tokio::spawn(conn);
        let sent = Instant::now();
        let request = Request::get("http://stream.test/stream/slow")
            .body(Full::new(Bytes::new()))
            .expect("request");
        let response = sender.send_request(request).await.expect("answered");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.expect("the body reads").to_bytes();
        assert_eq!(body, "slow");
        let closed = closed_after(sent, conn, HEADER_TIMEOUT).await;
        drop(sender);
        closed
    };
    let (http1, http2) = tokio::join!(http1, http2);

    for (version, closed) in [("HTTP/1.1", http1), ("HTTP/2", http2)] {
        assert!(closed >= IDLE_TIMEOUT, "{version} closed {closed:?} after its request");
    }

    runtime.shutdown();
}

// an HTTP/1.1 client connection to `addr`, driven on its own task
async fn http1_client(
    addr: SocketAddr,
) -> (SendRequest<Full<Bytes>>, JoinHandle<hyper::Result<()>>) {
    let stream = TcpStream::connect(addr).await.expect("the server accepts");
    let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("the HTTP/1.1 handshake");
    (sender, tokio::spawn(conn))
}

// the body of the `200` a `GET` of `path` is answered with
async fn fetch(sender: &mut SendRequest<Full<Bytes>>, path: &str) -> String {
    sender.ready().await.expect("the connection is ready");
    let response = sender.send_request(stream_request(path)).await.expect("answered");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.expect("the body reads").to_bytes();
    String::from_utf8(body.to_vec()).expect("a UTF-8 body")
}

fn stream_request(path: &str) -> Request<Full<Bytes>> {
    Request::get(path).header(HOST, "stream.test").body(Full::new(Bytes::new())).expect("request")
}

// how long after `sent` the server closed `conn`, which is still open past
// twice the header limit
async fn closed_after(
    sent: Instant, conn: JoinHandle<hyper::Result<()>>, header_timeout: Duration,
) -> Duration {
    tokio::time::sleep_until((sent + header_timeout * 2).into()).await;
    assert!(!conn.is_finished(), "the connection outlives the header limit");
    let _ = tokio::time::timeout(Duration::from_secs(10), conn)
        .await
        .expect("the server closes the idle connection");
    sent.elapsed()
}

// The client asks for an endless flood and reads none of it. The send limit
// closes its connection, which ends the guest and frees the gate's one slot.
#[tokio::test]
async fn stalled_reader() {
    let options = ServerOptions {
        send_timeout: Duration::from_millis(300),
        ..ServerOptions::default()
    };
    let (runtime, addr) = serve_stream(options, Some(1)).await;
    let guest = runtime.guest(&GuestId::from("guest")).await.expect("the guest loads");

    let mut client = TcpStream::connect(addr).await.expect("the server accepts");
    client
        .write_all(b"GET /stream/flood HTTP/1.1\r\nhost: stream.test\r\n\r\n")
        .await
        .expect("the request is sent");
    in_flight(&runtime).await;

    let freed = tokio::time::timeout(Duration::from_secs(10), runtime.lease(guest))
        .await
        .expect("the slot frees once the send limit closes the connection");
    drop(freed);
    read_to_close(&mut client).await;

    runtime.shutdown();
}

// The guest pauses three times the send limit between chunks. Time the guest
// takes to write is not time waiting on the client, so the stream completes.
#[tokio::test]
async fn quiet_stream() {
    let options = ServerOptions {
        send_timeout: Duration::from_millis(100),
        ..ServerOptions::default()
    };
    let (runtime, addr) = serve_stream(options, None).await;

    let mut client = TcpStream::connect(addr).await.expect("the server accepts");
    client
        .write_all(b"GET /stream/paced HTTP/1.1\r\nhost: stream.test\r\nconnection: close\r\n\r\n")
        .await
        .expect("the request is sent");
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(10), client.read_to_string(&mut response))
        .await
        .expect("the connection closes")
        .expect("the response reads");

    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert_eq!(response.matches("paced\n").count(), 3, "{response}");
    assert!(response.ends_with("\r\n0\r\n\r\n"), "{response}");

    runtime.shutdown();
}

// With a cap of one, a new connection closes the idle one to be admitted. A
// later connection waits while the only one is reading a stream, and is
// answered once that one closes.
#[tokio::test]
async fn connection_cap() {
    let options = ServerOptions {
        max_connections: NonZeroUsize::new(1),
        ..ServerOptions::default()
    };
    let (runtime, addr) = serve_stream(options, None).await;

    // an idle connection gives way to a new one
    let (mut first, first_conn) = http1_client(addr).await;
    assert_eq!(fetch(&mut first, "/stream/slow").await, "slow");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!first_conn.is_finished(), "an answered connection stays open");
    let (mut second, second_conn) = http1_client(addr).await;
    assert_eq!(fetch(&mut second, "/stream/slow").await, "slow");
    let _ = tokio::time::timeout(Duration::from_secs(10), first_conn)
        .await
        .expect("the idle connection is closed");

    // a busy connection does not, so a new one waits until it closes
    second.ready().await.expect("the connection is ready");
    let endless = second.send_request(stream_request("/stream/endless")).await.expect("answered");
    let mut endless = endless.into_body();
    endless.frame().await.expect("a chunk").expect("the chunk reads");
    let (mut third, _third_conn) = http1_client(addr).await;
    let waiting = tokio::spawn(async move { fetch(&mut third, "/stream/slow").await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!waiting.is_finished(), "a connection over the cap waits");

    drop(endless);
    drop(second);
    second_conn.abort();
    let answered = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("the waiting connection is answered")
        .expect("the request task joins");
    assert_eq!(answered, "slow");

    runtime.shutdown();
}

const ECHO_PACKAGE: &str = "test:echo@1.0.0";

// a registry holding one release, the echo guest's, which it answers `delay`
// after it is asked, counting each ask
struct SlowRegistry {
    bytes: Vec<u8>,
    delay: Duration,
    asked: Arc<AtomicUsize>,
}

impl RegistrySource for SlowRegistry {
    fn acquire<'a>(
        &'a self, package: &'a str, endpoint: Option<&'a str>, grants: &'a Grants,
    ) -> BoxFuture<'a, Result<Vec<u8>, AcquireError>> {
        Box::pin(async move {
            assert_eq!(package, ECHO_PACKAGE);
            assert_eq!(endpoint, None, "a declared package names no registry of its own");
            assert_eq!(
                *grants,
                Grants::all(),
                "a declared package is the deployment's word, held to no guest's grants"
            );
            self.asked.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(self.bytes.clone())
        })
    }
}

// A declared guest loads at its first request, and the registry takes `LOAD`
// to answer, so a deadline counted from the slot lies at least `LOAD` past
// the request's arrival.
#[tokio::test]
async fn slow_load() {
    const LOAD: Duration = Duration::from_millis(300);
    const GUEST_TIMEOUT: Duration = Duration::from_secs(30);

    let bytes = std::fs::read(test_programs::HTTP_INCOMING_ECHO).expect("guest bytes");
    let runtime = Deployment::new()
        .entry(GuestEntry::package(ECHO_PACKAGE).route_http("/echo"))
        .guest_timeout(GUEST_TIMEOUT)
        .boot(Backends::defaults().await, |deployment| {
            deployment.registry_source(SlowRegistry {
                bytes,
                delay: LOAD,
                asked: Arc::default(),
            });
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");

    let request = Request::get("/echo?message=late")
        .header(HOST, "echo.test")
        .body(Full::new(Bytes::new()))
        .expect("request");
    let earliest = epoch_millis(SystemTime::now() + LOAD + GUEST_TIMEOUT);
    let response = handler.handle(request).await.expect("handled");
    let latest = epoch_millis(SystemTime::now() + GUEST_TIMEOUT);
    assert_eq!(response.status(), StatusCode::OK);
    let (echo, deadline) = echoed(response).await;
    assert_eq!(echo["message"], "late");
    assert!(
        deadline.is_some_and(|deadline| (earliest..=latest).contains(&deadline)),
        "{deadline:?}"
    );

    runtime.shutdown();
}

// Two requests arrive before a declared guest has loaded, and the first is
// dropped while the registry answers: the second still loads the guest, from
// the one acquisition the first began.
#[tokio::test]
async fn dropped_load() {
    const LOAD: Duration = Duration::from_millis(300);

    let bytes = std::fs::read(test_programs::HTTP_INCOMING_ECHO).expect("guest bytes");
    let asked = Arc::new(AtomicUsize::new(0));
    let registry = SlowRegistry {
        bytes,
        delay: LOAD,
        asked: Arc::clone(&asked),
    };
    let runtime = Deployment::new()
        .entry(GuestEntry::package(ECHO_PACKAGE).route_http("/echo"))
        .boot(Backends::defaults().await, |deployment| {
            deployment.registry_source(registry);
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");
    let request = |message: &str| {
        Request::get(format!("/echo?message={message}"))
            .header(HOST, "echo.test")
            .body(Full::new(Bytes::new()))
            .expect("request")
    };

    let (dropped, kept) = tokio::join!(
        tokio::time::timeout(LOAD / 3, handler.handle(request("dropped"))),
        handler.handle(request("kept"))
    );
    assert!(dropped.is_err(), "the first request is dropped while the guest loads");
    let response = kept.expect("handled");
    assert_eq!(response.status(), StatusCode::OK);
    let (echo, _) = echoed(response).await;
    assert_eq!(echo["message"], "kept");
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the guest was acquired once");

    runtime.shutdown();
}

// An MCP tool awaits a capability before it answers, served through the
// guest's `wasi:http` handler.
#[tokio::test]
async fn http_mcp_server() {
    let guest = std::fs::read(test_programs::HTTP_MCP_SERVER).expect("guest bytes");
    let backends = Backends::defaults().await.config([("GREETING", "hello")]);
    let runtime = Deployment::new()
        .entry(GuestEntry::new("guest", guest).route_http("/mcp"))
        .boot(backends, |deployment| {
            deployment.host::<WasiHttp>()?;
            deployment.host::<WasiConfig>()?;
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");
    let handler = HttpHandler::new(&runtime)
        .expect("http routes consistent")
        .expect("the guest exports the http handler");

    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "greet", "arguments": { "name": "ann" } },
    });
    let request = Request::post("/mcp")
        .header(HOST, "mcp.test")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(call.to_string())))
        .expect("request");
    let response = handler.handle(request).await.expect("handled");

    assert_eq!(response.status(), StatusCode::OK);
    let reply = collect(response).await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(reply["result"]["content"][0]["text"], "hello, ann", "{reply}");

    runtime.shutdown();
}

async fn collect(response: Response<omnia_wasi_http::OutgoingBody>) -> Value {
    let body = response.into_body().collect().await.expect("body streams").to_bytes();
    serde_json::from_slice(&body).expect("JSON body")
}

// the data frames a body carried and the error it ended in, read under a
// bound so a body that never ends fails the test rather than hanging it
async fn drain(
    response: Response<omnia_wasi_http::OutgoingBody>,
) -> (Vec<Bytes>, Option<anyhow::Error>) {
    let mut body = response.into_body();
    let mut chunks = Vec::new();
    let read = async {
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => chunks.extend(frame.into_data().ok()),
                Err(error) => return Some(error),
            }
        }
        None
    };
    let error = tokio::time::timeout(Duration::from_secs(10), read).await.expect("the body ends");
    (chunks, error)
}

// the echo with its deadline split out, since the deadline differs per request
async fn echoed(response: Response<omnia_wasi_http::OutgoingBody>) -> (Value, Option<u64>) {
    let mut echo = collect(response).await;
    let deadline = echo.as_object_mut().and_then(|fields| fields.remove("deadline"));
    (echo, deadline.as_ref().and_then(Value::as_u64))
}

fn epoch_millis(instant: SystemTime) -> u64 {
    let since_epoch = instant.duration_since(UNIX_EPOCH).expect("after the epoch");
    u64::try_from(since_epoch.as_millis()).expect("fits in u64 milliseconds")
}

// `0` leaves a new connection no time to complete, so startup refuses it
// rather than reading it as no timeout.
#[test]
fn zero_connect_timeout() {
    let error =
        ConnectOptions::load_from(|name| (name == "HTTP_CONNECT_TIMEOUT").then(|| "0".to_owned()))
            .expect_err("a zero connect timeout is refused");
    assert!(error.to_string().contains("HTTP_CONNECT_TIMEOUT"), "{error}");

    let options = ConnectOptions::load_from(|_| None).expect("defaults load");
    assert_eq!(options.connect_timeout.get(), 10);
}

// `0` would close every connection at once, so startup refuses each limit,
// and the cap, rather than reading it as none.
#[test]
fn zero_server_limits() {
    for name in [
        "HTTP_HEADER_TIMEOUT_MS",
        "HTTP_IDLE_TIMEOUT_MS",
        "HTTP_SEND_TIMEOUT_MS",
        "HTTP_MAX_CONNECTIONS",
    ] {
        let error = ServerOptions::load_from(|key| (key == name).then(|| "0".to_owned()))
            .expect_err("a zero limit is refused");
        let detail = format!("{error:#}");
        assert!(detail.contains(name), "{detail}");
    }
}
