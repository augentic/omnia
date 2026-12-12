//! The command façade's exit plumbing through the real runtime: the status a
//! `command::export!` guest's `Response` carries is the status the host
//! observes. A guest that blocks on the host also runs in a pool of one
//! instance.

#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use omnia::{ExitStatus, GuestId, RuntimeOptions, SourceSpec};
use omnia_test::host::{Backends, Deployment, Metrics, Run, precompiled};
use omnia_wasi_otel::WasiOtel;

test_programs::foreach_command!();

// booted by most tests here, so compiled once
fn exit_map() -> SourceSpec {
    precompiled(test_programs::COMMAND_EXIT_MAP).expect("the exit-map guest precompiles")
}

async fn captured(args: &[&str]) -> Run {
    Deployment::new()
        .guest("cli", exit_map())
        .args(args.iter().copied())
        .captured()
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("deployment runs")
}

// Each verb's status, beside what the guest wrote to each stream and what
// the host logged apart from them. `command::export!` stamps the guest
// crate's version and description where the router set none;
// `test-programs` shares the workspace version.
#[tokio::test]
async fn command_exit_map() {
    let run = captured(&["ok"]).await;
    assert_eq!(run.status.code_u8(), 0);
    assert_eq!(run.stdout, "ok\n");
    assert_eq!(run.stderr, "", "a success writes nothing to stderr");
    assert!(run.logs.contains("wasi:cli/run exited"), "the host's logs: {}", run.logs);

    let run = captured(&["--format", "json", "missing"]).await;
    assert_eq!(run.status.code_u8(), 2, "the exit ignores the format");
    assert_eq!(run.stdout, "", "a refusal writes nothing to stdout");
    assert!(run.stderr.contains("refused as not found"), "the envelope: {}", run.stderr);

    for (verb, code) in [("bad", 1), ("upstream", 4), ("taken", 5), ("bogus", 64)] {
        assert_eq!(captured(&[verb]).await.status.code_u8(), code, "{verb}");
    }

    let run = captured(&["--version"]).await;
    assert_eq!(run.status.code_u8(), 0);
    assert_eq!(run.stdout, format!("exit-map {}\n", env!("CARGO_PKG_VERSION")));

    let run = captured(&["--help"]).await;
    assert_eq!(run.status.code_u8(), 0);
    assert!(
        run.stdout.starts_with("Guest scenario programs driven by the e2e test suites"),
        "the crate description opens help: {}",
        run.stdout
    );
}

// One instance derives a pool of two stacks, one memory, and four core
// instances and tables.
#[tokio::test]
async fn command_blocking() {
    let status = Deployment::new()
        .guest("cli", test_programs::COMMAND_BLOCKING)
        .args(["wait"])
        .options(RuntimeOptions {
            pool_max_instances: 1,
            ..RuntimeOptions::default()
        })
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("the guest runs in a pool of one instance");
    assert_eq!(status, ExitStatus::SUCCESS);
}

// A command run competes with the triggers serving beside it, so it waits on a
// full gate rather than failing.
#[tokio::test]
async fn queued_command() {
    let metrics = Metrics::install();
    let runtime = Deployment::new()
        .guest("cli", exit_map())
        .args(["ok"])
        .options(RuntimeOptions {
            max_concurrent_invocations: Some(1),
            ..RuntimeOptions::default()
        })
        .boot(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("runtime boots");

    // with the only slot held, the run waits for it
    let guest = runtime.guest(&GuestId::from("cli")).await.expect("the guest loads");
    let lease = runtime.try_lease(guest, "test").expect("the gate is empty");
    let release = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(runtime.invocations().waiting, 1);
        drop(lease);
    };
    let ((), status) = tokio::join!(release, runtime.run_command());
    assert_eq!(status.expect("command runs"), ExitStatus::SUCCESS);

    // the run asks for its slot just after the hold starts, so its one wait
    // spans most of the hold's 100 ms
    let waited = metrics.observations("invocations_wait_time");
    assert_eq!(waited.count, 1);
    assert!(waited.sum >= 0.05, "{waited:?}");

    runtime.shutdown();
}

// The cli trigger takes no routes, so the refusal of two unmarked exporters
// sends the operator to the mark.
#[tokio::test]
async fn unmarked_commands() {
    let err = Deployment::new()
        .guest("exit_map", exit_map())
        .guest("blocking", test_programs::COMMAND_BLOCKING)
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect_err("neither exporter is marked");
    let text = format!("{err:#}");
    for needle in ["2 guests export wasi:cli/run", "blocking", "exit_map", "command = true"] {
        assert!(text.contains(needle), "`{needle}` missing from: {text}");
    }
}
