//! End-to-end tests for `omnia:vault`: every scenario runs a real guest
//! component from `crates/test-programs` through the omnia runtime against
//! the in-memory default. The guest asserts what it observes across the
//! boundary (and traps on failure); the host side seeds the locker and
//! asserts what persisted after the run.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use omnia::{Connect as _, ExitStatus, Provides};
use omnia_test::host::{Backends, Deployment};
use omnia_wasi_otel::WasiOtel;
use omnia_wasi_vault::{
    ConnectOptions, Error, FutureResult, Locker, VaultClient, VaultDefault, WasiVault,
};

// Every guest program in `crates/test-programs` must have a matching test
// here; a new program without one fails to compile.
test_programs::foreach_vault!();

async fn run_guest<B: Provides<WasiVault> + Provides<WasiOtel>>(wasm: &str, backends: B) {
    let status = Deployment::new()
        .guest("guest", wasm)
        .run_host::<WasiVault, _>(backends)
        .await
        .expect("guest runs");
    assert_eq!(status, ExitStatus::SUCCESS, "guest `{wasm}` failed");
}

async fn declaring(lockers: &[&str]) -> VaultDefault {
    let options = ConnectOptions {
        lockers: lockers.iter().map(|&locker| locker.to_owned()).collect(),
    };
    VaultDefault::connect_with(options).await.expect("in-memory vault")
}

#[tokio::test]
async fn vault_secret_store() {
    // `omnia_test::contract::vault` runs over the store's own locker and `second`
    let lockers = declaring(&["default", "second"]).await;

    run_guest(test_programs::VAULT_SECRET_STORE, Backends::defaults().await.vault(lockers)).await;
}

#[tokio::test]
async fn vault_default_locker() {
    let backends = Backends::defaults().await.vault(declaring(&["default"]).await);
    let locker = backends.vault.open_locker("default".to_owned()).await.expect("locker");
    locker.set("seeded".to_owned(), b"from-host".to_vec()).await.expect("seed");
    for n in 0..=1_000 {
        locker.set(format!("bulk-{n:04}"), b"x".to_vec()).await.expect("seed");
    }

    run_guest(test_programs::VAULT_DEFAULT_LOCKER, backends.clone()).await;

    // Persisted state: the secret the guest left.
    assert_eq!(locker.get("kept".to_owned()).await.expect("get"), Some(b"v".to_vec()));
}

// each scripted locker name selects an error from `get`, not `open_locker`
#[derive(Clone, Debug, Default)]
struct Faulting {
    opened: Arc<Mutex<Vec<String>>>,
}

impl VaultClient for Faulting {
    fn open_locker(&self, identifier: String) -> FutureResult<Arc<dyn Locker>> {
        let fault: fn() -> anyhow::Error = match identifier.as_str() {
            "denied" => || Error::Denied("denied by the suite".to_owned()).into(),
            "invalid" => || Error::Invalid("invalid in the suite".to_owned()).into(),
            "unsupported" => || Error::Unsupported("unsupported by the suite".to_owned()).into(),
            "unavailable" => || Error::Unavailable("unavailable in the suite".to_owned()).into(),
            "other" => || anyhow::anyhow!("an untyped backend failure"),
            _ => panic!("unexpected locker `{identifier}`"),
        };
        self.opened.lock().expect("opened lockers").push(identifier);
        Box::pin(async move { Ok(Arc::new(Faulty(fault)) as Arc<dyn Locker>) })
    }
}

#[derive(Debug)]
struct Faulty(fn() -> anyhow::Error);

impl Locker for Faulty {
    fn get(&self, _name: String) -> FutureResult<Option<Vec<u8>>> {
        let fault = (self.0)();
        Box::pin(async move { Err(fault) })
    }

    fn set(&self, _name: String, _value: Vec<u8>) -> FutureResult<()> {
        unreachable!("the scenario sets no secret")
    }

    fn delete(&self, _name: String) -> FutureResult<()> {
        unreachable!("the scenario deletes no secret")
    }

    fn exists(&self, _name: String) -> FutureResult<bool> {
        unreachable!("the scenario checks no secret")
    }

    fn list_ids(&self) -> FutureResult<Vec<String>> {
        unreachable!("the scenario lists no locker")
    }
}

#[tokio::test]
async fn vault_error_codes() {
    let backends = Backends::defaults().await.vault(Faulting::default());

    run_guest(test_programs::VAULT_ERROR_CODES, backends.clone()).await;

    let opened = backends.vault.opened.lock().expect("opened lockers").clone();
    assert_eq!(opened, ["denied", "invalid", "unsupported", "unavailable", "other"]);
}
