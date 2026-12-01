//! The limits the runtime sets on a guest by itself, through the real
//! runtime: a guest that loops for ever ends at its guest timeout, one that
//! grows its memory stops at `MAX_MEMORY_BYTES`, and the looping one traps
//! once a `MAX_FUEL` budget runs out.

#![cfg(not(target_arch = "wasm32"))]

use std::thread;
use std::time::Duration;

use omnia::{ExitStatus, RuntimeOptions};
use omnia_test::host::{Backends, Deployment, HandleError, deliver};
use omnia_wasi_messaging::WasiMessaging;
use omnia_wasi_otel::WasiOtel;
use tokio::sync::oneshot;

test_programs::foreach_hostile!();

// how long a delivery may take before the test fails rather than hangs
const BOUND: Duration = Duration::from_secs(10);

// Nothing else on the guest's single-threaded executor runs while it loops,
// so only the runtime's epoch ticker can interrupt it.
#[tokio::test]
async fn hostile_spin() {
    const TIMEOUT: Duration = Duration::from_millis(500);

    let deployment =
        Deployment::new().guest("spin", test_programs::HOSTILE_SPIN).guest_timeout(TIMEOUT);

    let error = run_guest(deployment).await.expect_err("a looping guest is an error");
    assert!(
        matches!(error, HandleError::TimedOut(limit) if limit == TIMEOUT),
        "unexpected error: {error}"
    );
}

// The limit is a whole number of pages, so the guest's memory can reach it
// exactly.
#[tokio::test]
async fn hostile_grow() {
    const LIMIT: usize = 16 << 20;

    let status = Deployment::new()
        .guest("grow", test_programs::HOSTILE_GROW)
        .args([LIMIT.to_string()])
        .options(RuntimeOptions {
            max_memory_bytes: LIMIT,
            ..RuntimeOptions::default()
        })
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("deployment runs");
    assert_eq!(status, ExitStatus::SUCCESS, "the guest's assertions held");
}

// The budget is well above what instantiation spends, and the guest timeout
// outlasts the test's bound, so only the budget can end the delivery.
#[tokio::test]
async fn hostile_fuel() {
    let deployment = Deployment::new()
        .guest("spin", test_programs::HOSTILE_SPIN)
        .options(RuntimeOptions {
            max_fuel: 100_000_000,
            ..RuntimeOptions::default()
        })
        .guest_timeout(Duration::from_mins(1));

    let error = run_guest(deployment).await.expect_err("a guest out of fuel is an error");
    assert!(
        matches!(&error, HandleError::Trapped(trap) if trap.contains("all fuel consumed by WebAssembly")),
        "unexpected error: {error}"
    );
}

// Boots `deployment` and delivers it one message on a single-threaded
// executor in a thread of its own. Only the delivery is bounded, since the
// boot compiles the guest. A guest that never pauses fails the test at its
// bound, and holds its thread until the test process exits.
async fn run_guest(deployment: Deployment) -> Result<(), HandleError> {
    let (booted, on_boot) = oneshot::channel();
    let (outcome, on_outcome) = oneshot::channel();
    thread::spawn(move || {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the guest's executor builds");
        executor.block_on(async move {
            let runtime = deployment
                .boot(Backends::defaults().await, |deployment| {
                    deployment.host::<WasiMessaging>()?;
                    deployment.host::<WasiOtel>()?;
                    Ok(())
                })
                .await
                .expect("runtime boots");
            let _ = booted.send(());
            let _ = outcome.send(deliver(&runtime, "spin", "").await);
            runtime.shutdown();
        });
    });

    on_boot.await.expect("the guest's thread boots its runtime");
    tokio::time::timeout(BOUND, on_outcome)
        .await
        .expect("the delivery ends within its bound")
        .expect("the guest's thread reports the outcome")
}
