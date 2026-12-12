//! The guest scenario programs the e2e suites drive, from both sides of the
//! boundary: on `wasm32` the programs' shared helpers, and natively their
//! compiled artifacts. `docs/guides/testing-policy.md` describes the
//! pipeline.

cfg_select! {
    target_arch = "wasm32" => {
        mod helpers;
        pub use helpers::*;
    }
    _ => {
        include!(concat!(env!("OUT_DIR"), "/gen.rs"));
    }
}
