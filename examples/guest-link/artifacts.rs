//! Where Cargo writes the guests the `guest-link` hosts read.

use std::env;
use std::path::{Path, PathBuf};

// `CARGO_TARGET_DIR` moves the build's output, and `make example` follows it too
pub fn dir() -> PathBuf {
    let target = env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"), PathBuf::from);
    target.join("wasm32-wasip3/debug/examples")
}
