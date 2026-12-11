//! End-to-end tests for `omnia:config`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime. The guest
//! asserts what it observes across the boundary (and traps on failure). The
//! seeded scenarios run over the map-backed default seeded by
//! `Backends::config`, the served row over the default connected to the test
//! process's environment, and the error row over a faulting backend that
//! records each key it is asked for. A malformed `CONFIG_KEYS` is refused
//! before any guest runs.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use omnia::{Connect as _, ExitStatus, FutureResult, Provides};
use omnia_test::host::{Deployment, Run};
use omnia_wasi_config::{ConfigClient, ConfigDefault, ConnectOptions, Error, WasiConfig};
use omnia_wasi_otel::{OtelClient, OtelDefault, WasiOtel};

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_config!();

// runs the guest with its streams and the host's logs captured
async fn run_guest<B>(wasm: &str, backends: B, args: Vec<String>) -> Run
where
    B: Provides<WasiConfig> + Provides<WasiOtel>,
{
    let captured = Deployment::new().guest("guest", wasm).args(args).captured();
    let run = captured
        .run_host::<WasiConfig, _>(backends)
        .await
        .unwrap_or_else(|error| panic!("guest runs: {error:#}\n{}", captured.stderr()));
    assert_eq!(run.status, ExitStatus::SUCCESS, "guest `{wasm}` failed: {}", run.stderr);
    run
}

#[tokio::test]
async fn config_seeded() {
    let backends = omnia_test::host::Backends::defaults().await.config([
        ("GREETING", "hello"),
        ("EMPTY", ""),
        ("API_KEY", "config-secret-marker"),
        ("ORDERS_CURRENCY", "nzd"),
        ("ORDERS_REGION", "eu"),
        ("ORDERS_TYPE", "order"),
        ("RETRIES", "3"),
    ]);

    let run = run_guest(test_programs::CONFIG_SEEDED, backends, Vec::new()).await;

    // the guest read the key's value, which never reached the host's logs
    assert!(run.logs.contains("wasi:cli/run exited"), "the host's logs: {}", run.logs);
    assert!(!run.logs.contains("config-secret-marker"), "the value reached the host's logs");
}

// Cargo sets `CARGO_PKG_*` and `CARGO_MANIFEST_*` on every test process. The
// keys name a whole variable, a prefix, and a variable the process leaves
// unset, and `CARGO_PKG_VERSION` is withheld. The command guest runs on the
// test's own task, so the run's logs hold the host's warnings.
#[tokio::test]
async fn config_served() {
    const KEYS: &str = "CARGO_PKG_NAME, CARGO_MANIFEST_*, OMNIA_CONFIG_SERVED_UNSET";
    let unset = "OMNIA_CONFIG_SERVED_UNSET";
    assert!(std::env::var_os(unset).is_none(), "`{unset}` is unset");
    for name in ["CARGO_PKG_NAME", "CARGO_MANIFEST_DIR", "CARGO_PKG_VERSION"] {
        assert!(std::env::var_os(name).is_some(), "cargo sets `{name}`");
    }

    let options =
        ConnectOptions::load_from(|name| (name == "CONFIG_KEYS").then(|| KEYS.to_owned()))
            .expect("every entry is a pattern");
    let mut backends = omnia_test::host::Backends::defaults().await;
    backends.config = ConfigDefault::connect_with(options).await.expect("default connects");

    let served = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| name == "CARGO_PKG_NAME" || name.starts_with("CARGO_MANIFEST_"))
        .map(|(name, value)| format!("{name}={value}"));
    let args = served.chain(["CARGO_PKG_VERSION".to_owned(), unset.to_owned()]).collect();

    let run = run_guest(test_programs::CONFIG_SERVED, backends, args).await;

    // one warning for the withheld variable, though the guest read it twice
    let warnings: Vec<&str> = run
        .logs
        .lines()
        .filter(|line| line.contains(" WARN ") && line.contains("omnia_wasi_config"))
        .collect();
    let [warning] = warnings[..] else {
        panic!("warned {} times, not once: {}", warnings.len(), run.logs);
    };
    assert!(warning.contains("CARGO_PKG_VERSION"), "warned of another key: {warning}");
}

#[test]
fn malformed_keys() {
    let lookup = |name: &str| (name == "CONFIG_KEYS").then(|| "ORDERS_URL, ORDERS-URL".to_owned());
    let err = ConnectOptions::load_from(lookup).expect_err("`ORDERS-URL` is not a pattern");
    assert_eq!(
        err.to_string(),
        "`CONFIG_KEYS` is invalid: `ORDERS-URL` is not a variable name, or a prefix of one that \
         ends in `*`"
    );
}

// `omnia_test`'s bundle holds the default backend alone, and the error row
// runs over a faulting one
#[derive(Clone, Debug)]
struct Backends {
    config: Faulting,
    otel: OtelDefault,
}

impl Provides<WasiConfig> for Backends {
    fn borrow(&mut self) -> &dyn ConfigClient {
        &self.config
    }
}

impl Provides<WasiOtel> for Backends {
    fn borrow(&mut self) -> &dyn OtelClient {
        &self.otel
    }
}

// fails `get` with the kind a key is named for, records each key so the run's
// exchanges are pinned, and lists nothing
#[derive(Clone, Debug, Default)]
struct Faulting {
    keys: Arc<Mutex<Vec<String>>>,
}

impl ConfigClient for Faulting {
    fn get(&self, key: String) -> FutureResult<Option<String>> {
        let fault: anyhow::Error = match key.as_str() {
            "NOT_FOUND" => Error::NotFound("not found by the suite".to_owned()).into(),
            "DENIED" => Error::Denied("denied by the suite".to_owned()).into(),
            "INVALID" => Error::Invalid("invalid in the suite".to_owned()).into(),
            "UNSUPPORTED" => Error::Unsupported("unsupported by the suite".to_owned()).into(),
            "UNAVAILABLE" => Error::Unavailable("unavailable in the suite".to_owned()).into(),
            _ => anyhow::anyhow!("an untyped backend failure"),
        };
        self.keys.lock().expect("keys asked for").push(key);
        async move { Err(fault) }.boxed()
    }
}

#[tokio::test]
async fn config_error_codes() {
    let backends = Backends {
        config: Faulting::default(),
        otel: OtelDefault,
    };

    run_guest(test_programs::CONFIG_ERROR_CODES, backends.clone(), Vec::new()).await;

    let keys = backends.config.keys.lock().expect("keys asked for").clone();
    assert_eq!(keys, ["NOT_FOUND", "DENIED", "INVALID", "UNSUPPORTED", "UNAVAILABLE", "OTHER"]);
}
