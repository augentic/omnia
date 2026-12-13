//! The component runtime harness and the backends a deployment runs over.
//!
//! A manifest-driven [`Deployment`] boots over a [`Backends`] bundle of the
//! runtime's in-memory defaults, each swappable for a scripted or recording
//! backend. [`send`] and [`deliver`] drive one trigger in process,
//! [`Metrics`] reads back what the runtime counted, and [`scratch`] gives
//! each test a directory of its own.

mod backends;
mod deployment;
mod http;
mod metrics;
mod model;
mod precompiled;
mod readers;
mod scratch;
mod sink;
mod tables;
mod trigger;

use std::sync::{Mutex, MutexGuard, PoisonError};

pub use backends::{Backends, NoVcs, STATE_BUCKET};
pub use deployment::{Captured, Deployment, Run};
pub use http::{MatchedHttp, Recorded};
pub use metrics::{Metrics, Observations};
pub use model::{Lent, ScriptedModel};
pub use omnia_wasi_messaging::HandleError;
pub use precompiled::precompiled;
pub use scratch::{Scratch, scratch};
pub use sink::{Asked, Broadcasted, FixedIdentity, Sink};
pub use tables::{Ended, Executed, ScriptedTables, Transacted};
pub use trigger::{deliver, send};

/// The host-side `omnia:sql` values a [`ScriptedTables`] rule matches and
/// answers with.
pub mod sql {
    pub use omnia_wasi_sql::{Error, Field, ResultSet, Row, Value};
}

// a panicking assertion elsewhere must not hide what the run recorded
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
