//! End-to-end tests for `omnia:identity`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime. The guest
//! asserts what it observes across the boundary (and traps on failure).
//! `IdentityStub` records nothing, so a scenario whose host side asserts
//! what the backend was asked for runs against an inline backend that
//! records it.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use omnia::{Connect as _, ExitStatus, FutureResult, Provides};
use omnia_test::host::{Deployment, Run};
use omnia_wasi_identity::{
    AccessToken, Error, Identity, IdentityClient, IdentityStub, StubOptions, WasiIdentity,
};
use omnia_wasi_otel::{OtelClient, OtelDefault, WasiOtel};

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
    // `omnia_test::contract::identity` runs over the stub, which serves `default`
    let stub = IdentityStub::default();
    let backends = omnia_test::host::Backends::defaults().await.identity(stub);

    run_guest(test_programs::IDENTITY_TOKEN_ISSUER, backends).await;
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
