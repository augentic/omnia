//! Where Cargo writes the guests the `guest-link` hosts read.

use std::env;
use std::path::{Path, PathBuf};

// the host runs from inside Cargo's target directory, however that is set, so
// the nearest ancestor holding a `wasm32-wasip3` build is the one it shares
pub fn dir() -> PathBuf {
    let host = env::current_exe().unwrap_or_default();
    let target = host
        .ancestors()
        .find(|dir| dir.join("wasm32-wasip3").is_dir())
        .map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"), Path::to_path_buf);
    target.join("wasm32-wasip3/debug/examples")
}
