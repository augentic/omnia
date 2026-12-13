//! CLI command example runtime.
//!
//! The entire host is one [`omnia::runtime!`] invocation in **command mode**
//! (`mode: command`): it drives the sole `wasi:cli/run` guest exactly once and
//! the generated `main` exits with the guest's status. See `README.md`.

use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    mode: command,
    hosts: {
        WasiOtel: OtelDefault,
    },
});
