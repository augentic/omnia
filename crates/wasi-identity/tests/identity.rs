//! End-to-end tests for `omnia:identity`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime. The guest
//! asserts what it observes across the boundary (and traps on failure).
//! `IdentityStub` records nothing, so a scenario whose host side asserts
//! what the backend was asked for runs against an inline backend that
//! records it. `IdentityDefault` runs against `Issuer`, a loopback token
//! server the suite scripts.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use omnia::{Connect, ExitStatus, FutureResult, Provides};
use omnia_test::host::{Deployment, Run};
use omnia_wasi_identity::{
    AccessToken, Error, Identity, IdentityClient, IdentityDefault, IdentityStub, StubOptions,
    WasiIdentity,
};
use omnia_wasi_otel::{OtelClient, OtelDefault, WasiOtel};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_identity!();

#[derive(Clone, Debug)]
struct Backends {
    identity: RecordingIdentity,
    otel: OtelDefault,
}

impl Backends {
    fn new() -> Self {
        Self {
            identity: RecordingIdentity::default(),
            otel: OtelDefault,
        }
    }
}

impl Provides<WasiIdentity> for Backends {
    fn borrow(&mut self) -> &dyn IdentityClient {
        &self.identity
    }
}

impl Provides<WasiOtel> for Backends {
    fn borrow(&mut self) -> &dyn OtelClient {
        &self.otel
    }
}

// every `get-token` call the backend saw, as `(identity name, scopes)`
type Requests = Arc<Mutex<Vec<(String, Vec<String>)>>>;

// issues a fixed token, records every request, and refuses the name `missing`
#[derive(Clone, Debug, Default)]
struct RecordingIdentity {
    requests: Requests,
}

impl RecordingIdentity {
    fn requests(&self) -> Vec<(String, Vec<String>)> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl IdentityClient for RecordingIdentity {
    fn get_identity(&self, name: String) -> FutureResult<Arc<dyn Identity>> {
        let requests = Arc::clone(&self.requests);
        async move {
            if name == "missing" {
                anyhow::bail!("no identity named `{name}`");
            }
            Ok(Arc::new(Recorded { name, requests }) as Arc<dyn Identity>)
        }
        .boxed()
    }
}

#[derive(Debug)]
struct Recorded {
    name: String,
    requests: Requests,
}

impl Identity for Recorded {
    fn get_token(&self, scopes: Vec<String>) -> FutureResult<AccessToken> {
        self.requests.lock().expect("requests lock").push((self.name.clone(), scopes));
        async {
            Ok(AccessToken {
                token: "recorded-token".to_owned(),
                expires_in: 900,
            })
        }
        .boxed()
    }
}

async fn run_guest<B: Provides<WasiIdentity> + Provides<WasiOtel>>(wasm: &str, backends: B) {
    let status = Deployment::new()
        .guest("guest", wasm)
        .run_host::<WasiIdentity, _>(backends)
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest `{wasm}` failed");
}

// `run_guest` with the guest's streams and the host's logs captured
async fn run_captured<B>(wasm: &str, backends: B) -> Run
where
    B: Provides<WasiIdentity> + Provides<WasiOtel>,
{
    let captured = Deployment::new().guest("guest", wasm).captured();
    let run = captured
        .run_host::<WasiIdentity, _>(backends)
        .await
        .unwrap_or_else(|error| panic!("guest runs: {error:#}\n{}", captured.stderr()));
    assert_eq!(run.status, ExitStatus::SUCCESS, "guest `{wasm}` failed: {}", run.stderr);
    run
}

type Options = <IdentityDefault as Connect>::ConnectOptions;

// the default backend's options from the client's three required variables,
// any of which `vars` may replace, and the rest of `vars`
fn options(vars: &[(&str, &str)]) -> anyhow::Result<Options> {
    let required = [
        ("IDENTITY_CLIENT_ID", "suite-client"),
        ("IDENTITY_CLIENT_SECRET", "suite-secret"),
        ("IDENTITY_TOKEN_URL", "http://127.0.0.1/token"),
    ];
    Options::load_from(|name| {
        vars.iter()
            .chain(&required)
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

// how `Issuer` answers one token request
#[derive(Clone, Copy, Debug)]
enum Answer {
    // read the request, then hold the connection until the client hangs up
    Stall,
    Status(u16),
    Token,
}

// a loopback token server that answers each request it reads by its number,
// counted across connections, since the backend's one client keeps them alive
#[derive(Clone, Debug)]
struct Issuer {
    url: String,
    requests: Arc<AtomicUsize>,
}

impl Issuer {
    async fn issuing() -> Self {
        Self::serve(|_| Answer::Token).await
    }

    // a request past the script is answered `500`, which the test's count of
    // requests catches
    async fn scripted(script: &'static [Answer]) -> Self {
        Self::serve(move |n| script.get(n).copied().unwrap_or(Answer::Status(500))).await
    }

    async fn serve(answer: impl Fn(usize) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binding loopback");
        let url = format!("http://{}/token", listener.local_addr().expect("listener address"));
        let requests = Arc::new(AtomicUsize::new(0));

        let counted = Arc::clone(&requests);
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let conversation = Conversation {
                    stream,
                    buffered: Vec::new(),
                };
                let answer = Arc::clone(&answer);
                tokio::spawn(conversation.serve(Arc::clone(&counted), move |n| answer(n)));
            }
        });

        Self { url, requests }
    }

    // `IdentityDefault` over this issuer, with any further `vars`
    async fn identity(&self, vars: &[(&str, &str)]) -> IdentityDefault {
        let mut vars = vars.to_vec();
        vars.push(("IDENTITY_TOKEN_URL", &self.url));
        let options = options(&vars).expect("the issuer's options load");
        IdentityDefault::connect_with(options).await.expect("connecting to the issuer")
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

// one connection to `Issuer`, holding what it has read past the last request
struct Conversation {
    stream: TcpStream,
    buffered: Vec<u8>,
}

impl Conversation {
    async fn serve(mut self, requests: Arc<AtomicUsize>, answer: impl Fn(usize) -> Answer) {
        while self.next_request().await {
            let n = requests.fetch_add(1, Ordering::SeqCst);
            let reply = match answer(n) {
                Answer::Stall => {
                    while self.fill().await {}
                    return;
                }
                Answer::Status(code) => {
                    format!("HTTP/1.1 {code} Scripted\r\ncontent-length: 0\r\n\r\n")
                }
                Answer::Token => {
                    let body = format!(
                        r#"{{"access_token":"issued-{n}","token_type":"bearer","expires_in":3600}}"#
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    )
                }
            };
            if self.stream.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    // consumes one request, head and `content-length` body; false once the
    // client hangs up
    async fn next_request(&mut self) -> bool {
        let head_len = loop {
            if let Some(at) = self.buffered.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break at + 4;
            }
            if !self.fill().await {
                return false;
            }
        };

        let head = String::from_utf8_lossy(&self.buffered[..head_len]).to_ascii_lowercase();
        let body_len = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |value| value.trim().parse().expect("a numeric content-length"));
        while self.buffered.len() < head_len + body_len {
            if !self.fill().await {
                return false;
            }
        }

        self.buffered.drain(..head_len + body_len);
        true
    }

    async fn fill(&mut self) -> bool {
        let mut chunk = [0u8; 1024];
        match self.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => false,
            Ok(n) => {
                self.buffered.extend_from_slice(&chunk[..n]);
                true
            }
        }
    }
}

#[tokio::test]
async fn identity_credentials() {
    let backends = Backends::new();

    let run = run_captured(test_programs::IDENTITY_CREDENTIALS, backends.clone()).await;

    // Wire fidelity: the scopes reached the backend in order, under the
    // opened name, and the refused name never issued a token.
    assert_eq!(
        backends.identity.requests(),
        [("default".to_owned(), vec!["read".to_owned(), "write".to_owned()])]
    );

    // the token the backend issued reached the guest, never the host's logs
    assert!(run.logs.contains("wasi:cli/run exited"), "the host's logs: {}", run.logs);
    assert!(!run.logs.contains("recorded-token"), "the token reached the host's logs");
}

#[tokio::test]
async fn identity_named() {
    let options = StubOptions {
        names: vec!["default".to_owned(), "reports".to_owned()],
    };
    let stub = IdentityStub::connect_with(options).await.expect("identity stub");
    let backends = omnia_test::host::Backends::defaults().await.identity(stub);

    run_guest(test_programs::IDENTITY_NAMED, backends).await;
}

#[tokio::test]
async fn identity_token_issuer() {
    // `omnia_test::contract::identity` runs over the stub, which serves
    // `default`, and over `IdentityDefault`, whose issuer serves any scopes
    let stub = IdentityStub::default();
    let backends = omnia_test::host::Backends::defaults().await.identity(stub);
    run_guest(test_programs::IDENTITY_TOKEN_ISSUER, backends).await;

    let issuer = Issuer::issuing().await;
    let default = issuer.identity(&[]).await;
    let backends = omnia_test::host::Backends::defaults().await.identity(default);
    run_guest(test_programs::IDENTITY_TOKEN_ISSUER, backends).await;
}

#[tokio::test]
async fn identity_issuer_faults() {
    let issuer = Issuer::scripted(&[Answer::Stall, Answer::Status(503), Answer::Status(429)]).await;
    let default = issuer.identity(&[("IDENTITY_REQUEST_TIMEOUT_MS", "200")]).await;
    let backends = omnia_test::host::Backends::defaults().await.identity(default);

    tokio::time::timeout(
        Duration::from_secs(10),
        run_guest(test_programs::IDENTITY_ISSUER_FAULTS, backends),
    )
    .await
    .expect("every token request ends within its timeout");

    // the first failure was the timeout on a request the issuer read, not a
    // refused connection
    assert_eq!(issuer.requests(), 3);
}

// `0` leaves a token request no time to complete, so startup refuses it
// rather than reading it as no timeout.
#[test]
fn zero_request_timeout() {
    let error = options(&[("IDENTITY_REQUEST_TIMEOUT_MS", "0")])
        .expect_err("a zero request timeout is refused");
    assert!(format!("{error:#}").contains("IDENTITY_REQUEST_TIMEOUT_MS"), "{error:#}");

    let options = options(&[]).expect("defaults load");
    assert_eq!(options.request_timeout, Duration::from_millis(10_000));
}

#[test]
fn malformed_token_url() {
    for url in ["<token endpoint>", "ftp://issuer.example/token"] {
        let error = options(&[("IDENTITY_TOKEN_URL", url)])
            .expect_err("a token URL that is not http or https is refused");
        assert!(format!("{error:#}").contains("IDENTITY_TOKEN_URL"), "{url}: {error:#}");
    }
}

// fails `get_token` with the kind an identity is named for, delegating any
// other name, and records each name so the run's exchanges are pinned
#[derive(Clone, Debug)]
struct Faulting {
    inner: IdentityStub,
    opened: Arc<Mutex<Vec<String>>>,
}

impl IdentityClient for Faulting {
    fn get_identity(&self, name: String) -> FutureResult<Arc<dyn Identity>> {
        self.opened.lock().expect("opened identities").push(name.clone());
        let fault: fn() -> anyhow::Error = match name.as_str() {
            "denied" => || Error::Denied("denied by the suite".to_owned()).into(),
            "invalid" => || Error::Invalid("invalid in the suite".to_owned()).into(),
            "unsupported" => || Error::Unsupported("unsupported by the suite".to_owned()).into(),
            "unavailable" => || Error::Unavailable("unavailable in the suite".to_owned()).into(),
            "other" => || anyhow::anyhow!("an untyped backend failure"),
            _ => return self.inner.get_identity(name),
        };
        async move { Ok(Arc::new(Faulty(fault)) as Arc<dyn Identity>) }.boxed()
    }
}

#[derive(Debug)]
struct Faulty(fn() -> anyhow::Error);

impl Identity for Faulty {
    fn get_token(&self, _scopes: Vec<String>) -> FutureResult<AccessToken> {
        let fault = (self.0)();
        async move { Err(fault) }.boxed()
    }
}

#[tokio::test]
async fn identity_error_codes() {
    let faulting = Faulting {
        inner: IdentityStub::default(),
        opened: Arc::default(),
    };
    let backends = omnia_test::host::Backends::defaults().await.identity(faulting);

    run_guest(test_programs::IDENTITY_ERROR_CODES, backends.clone()).await;

    let opened = backends.identity.opened.lock().expect("opened identities").clone();
    assert_eq!(opened, ["undeclared", "denied", "invalid", "unsupported", "unavailable", "other"]);
}
