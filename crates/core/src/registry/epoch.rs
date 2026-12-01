//! # Epoch ticker
//!
//! Advances an engine's epoch on a fixed interval, so a guest that computes
//! without pausing still yields and still meets its deadline.

use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
use wasmtime::Engine;

// A thread, not a task: guests that never pause can hold every executor
// thread, and a runtime's shutdown waits for its tasks. The weak handle ends
// it within a tick of the engine, so it never pins the pooling reservation.
pub(super) fn start(engine: &Engine, tick: Duration) -> Result<()> {
    let engine = engine.weak();
    thread::Builder::new()
        .name("omnia-epoch".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(tick);
                let Some(engine) = engine.upgrade() else { break };
                engine.increment_epoch();
            }
        })
        .context("starting the epoch ticker")?;
    Ok(())
}
