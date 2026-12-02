#![doc = include_str!("../README.md")]
#[cfg(feature = "contract")]
pub mod contract;

cfg_select! {
    not(target_arch = "wasm32") => {
        mod script;

        #[cfg(feature = "build")]
        pub mod build;
        #[cfg(feature = "host")]
        pub mod host;

        pub use script::{Exchange, Seen, SeenFormat, SeenWorker};
    }
    _ => {
        // Name `futures` so a wasm build of `host` alone does not report it
        // unused. The native host is what enables it, and on wasm only the
        // contract rows call it.
        #[cfg(all(feature = "host", not(feature = "contract")))]
        use futures as _;
    }
}
