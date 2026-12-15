//! Direct-command deployment, entirely macro-expressed: one
//! [`omnia::runtime!`] invocation embeds the guest `build.rs` compiles. See
//! `README.md`.

use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    mode: command,
    hosts: {
        WasiOtel: OtelDefault,
    },
    guests: [
        { path: env!("CLI_WASM"), grants: all },
    ],
    env: {
        inherit: ["CLI_*"],
    },
});
