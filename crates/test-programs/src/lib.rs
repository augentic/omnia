//! The guest scenario programs the e2e suites drive: the programs' shared
//! helpers, and natively their compiled artifacts.
//! `docs/guides/testing-policy.md` describes the pipeline.

mod helpers;

pub use helpers::*;

// empty on `wasm32`, where `build.rs` compiles nothing
include!(concat!(env!("OUT_DIR"), "/gen.rs"));
