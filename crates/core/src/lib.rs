#![doc = include_str!("../README.md")]

mod artifact;
mod chain;
mod digest;
mod dispatch;
mod egress;
pub mod env;
mod error;
mod extensions;
mod grants;
mod host;
mod invoke;
mod mount;
mod names;
mod options;
mod registry;
mod runtime;
mod seam;
mod source;
mod store;
pub mod telemetry;
mod value;

pub use omnia_compile::CompileOptions;
pub use omnia_host_macros::{FromEnv, HostCtx};
pub use tracing_subscriber::filter::LevelFilter;
#[doc(hidden)]
pub use {anyhow, tokio, wasmtime, wasmtime_wasi};

pub use self::chain::{ChainCtx, ChainPolicy};
pub use self::digest::Digest;
pub use self::dispatch::{CallMounts, Dispatcher};
pub use self::egress::host_pattern;
pub use self::error::{Error, ErrorKind, PoolResource};
pub use self::extensions::Extensions;
pub use self::grants::Grants;
pub use self::host::{
    Backends, Connect, FromEnv, FutureResult, Host, HostCtx, HostView, NoOptions, Provides,
};
pub use self::mount::{Mount, MountRegistry, Reach, ReachedMount, ResolvedPreopen, plain_subpath};
#[doc(hidden)]
pub use self::names::{is_wit_package, wit_package};
pub use self::options::{PACKAGE_MAX_BYTES, RuntimeOptions};
pub use self::registry::{
    Guest, GuestId, HttpRoutes, PatternRoutes, Registry, Routes, TriggerRouter,
};
pub use self::runtime::{
    Bound, Entered, ExitStatus, Invocations, Lease, Policy, Runtime, RuntimeParts, WeakRuntime,
};
pub use self::seam::{LinkSeam, NoLinks};
pub use self::source::{LoadedGuest, RegistrySource, Source, SourceSpec, Verified};
pub use self::store::{MountLend, Stdio, StoreCtx};
pub use self::telemetry::Telemetry;
