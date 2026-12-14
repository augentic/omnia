//! Per-guest grants through the real runtime: a guest sees the variables and
//! mounts its grants list, and one importing code from a package outside its
//! `interfaces` is refused at admission.

use omnia::{ExitStatus, Grants, GuestEntry};
use omnia_test::host::{Backends, Deployment, scratch};
use omnia_wasi_otel::WasiOtel;

test_programs::foreach_grants!();

// The deployment inherits more variables than the guest's grants reach and
// mounts more directories than they name. The guest loads at its first use,
// so the grants are its entry's, read at that admission.
#[tokio::test]
async fn grants_reach() {
    let (data, logs) = (scratch(), scratch());
    let package = std::env::var("CARGO_PKG_NAME").expect("cargo sets `CARGO_PKG_NAME`");
    let grants = Grants::none().env(["CARGO_PKG_NAME"]).mounts(["data"]).interfaces(["*"]);

    let status = Deployment::new()
        .mount(data.mount_as("data", false))
        .mount(logs.mount_as("logs", true))
        .inherit(["CARGO_MANIFEST_DIR", "CARGO_PKG_*"])
        .entry(GuestEntry::new("reach", test_programs::GRANTS_REACH).command().grants(grants))
        .args([format!("CARGO_PKG_NAME={package}"), "data".to_owned()])
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the guest's assertions held");
}

// The deployment declares `data` writable, and the guest's grants reach it
// read-only, so the guest reads it and every write it tries is refused.
#[tokio::test]
async fn grants_read_only() {
    let data = scratch();
    data.write("seed.txt", "hello");
    let grants = Grants::none().mounts(["data"]).interfaces(["*"]);

    let status = Deployment::new()
        .mount(data.mount_as("data", true))
        .entry(
            GuestEntry::new("read_only", test_programs::GRANTS_READ_ONLY).command().grants(grants),
        )
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the guest's assertions held");
    assert_eq!(data.read("seed.txt").as_deref(), Some(&b"hello"[..]), "the seed is unchanged");
    assert_eq!(data.read("planted.txt"), None, "nothing was planted");
    assert!(!data.path().join("hooks").exists(), "no directory was made");
}

#[tokio::test]
async fn grants_writable() {
    let (data, logs) = (scratch(), scratch());
    logs.write("seed.txt", "hello");
    let grants = Grants::none().writable_mounts(["data", "logs"]).interfaces(["*"]);
    let guest =
        GuestEntry::new("writable", test_programs::GRANTS_WRITABLE).command().grants(grants);

    let status = Deployment::new()
        .mounts([data.mount_as("data", true), logs.mount_as("logs", false)])
        .entry(guest)
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the guest's assertions held");
    assert_eq!(data.read("out.txt").as_deref(), Some(&b"done"[..]));
    assert_eq!(logs.read("seed.txt").as_deref(), Some(&b"hello"[..]));
}

// Embedded bytes load at boot, so the refusal fails assembly before any
// guest runs. The guest imports `omnia:types` for its types alone, which no
// grant needs to name.
#[tokio::test]
async fn undeclared_interface() {
    let bytes = std::fs::read(test_programs::GRANTS_REACH).expect("reading the guest");

    let booted = Deployment::new()
        .entry(GuestEntry::new("reach", bytes).command().grants(Grants::none()))
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await;
    let Err(error) = booted else {
        panic!("the guest imports code from packages its grants omit");
    };
    let message = format!("{error:#}");
    assert!(
        message.contains(
            "guest `reach` imports code from packages its grants do not reach: add `omnia:otel`, \
             `wasi:cli`, `wasi:clocks`, `wasi:filesystem`, `wasi:random` to its `interfaces`"
        ),
        "{message}"
    );
    assert!(!message.contains("omnia:types"), "{message}");
}
