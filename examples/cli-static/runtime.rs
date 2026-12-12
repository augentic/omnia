//! Direct-command deployment, entirely macro-expressed: one
//! [`omnia::runtime!`] invocation embeds the guest `build.rs` compiles. See
//! `README.md`.

cfg_select! {
    not(target_arch = "wasm32") => {
        use omnia_wasi_otel::{OtelDefault, WasiOtel};

        omnia::runtime!({
            mode: command,
            hosts: {
                WasiOtel: OtelDefault,
            },
            guests: [
                { path: env!("CLI_WASM") },
            ],
            env: {
                inherit: ["CLI_*"],
            },
        });
    }
    _ => {
        fn main() {}
    }
}
