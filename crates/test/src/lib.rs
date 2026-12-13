#![doc = include_str!("../README.md")]

#[cfg(feature = "build")]
pub mod build;
#[cfg(feature = "contract")]
pub mod contract;
// the runtime and the hosts it links do not build for wasm32
#[cfg(all(feature = "host", not(target_arch = "wasm32")))]
pub mod host;
mod script;

// `host` enables `futures` on every target, and on wasm32 only the contract
// rows use it
#[cfg(all(target_arch = "wasm32", feature = "host", not(feature = "contract")))]
use futures as _;
pub use script::{Exchange, Seen, SeenFormat, SeenWorker};
