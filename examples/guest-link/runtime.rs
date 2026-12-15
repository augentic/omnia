//! Host-mediated dispatch between two guests, with the deployment manifest
//! assembled in Rust.
//!
//! The guests are read into bytes, so both load at boot. A `GuestEntry`
//! naming a path instead loads at the guest's first use (see `register.rs`).

use anyhow::Context as _;
use omnia::{DeploymentBuilder, GuestEntry, Manifest};
use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_otel::{OtelDefault, WasiOtel};

mod artifacts;

mod host {
    use super::*;

    omnia::runtime!({
        hosts: {
            WasiHttp: HttpDefault,
            WasiOtel: OtelDefault,
        }
    });
}

fn main() -> anyhow::Result<()> {
    let guests = artifacts::dir();
    let read = |file: &str| {
        std::fs::read(guests.join(file)).with_context(|| {
            format!(
                "{file} not built: cargo build -p example-guests --examples --target wasm32-wasip3"
            )
        })
    };
    let manifest = Manifest::new()
        .guest(
            GuestEntry::new("responder", read("guest_link_responder_wasm.wasm")?)
                .grants(omnia::Grants::all()),
        )
        .guest(
            GuestEntry::new("router", read("guest_link_router_wasm.wasm")?)
                .grants(omnia::Grants::all()),
        );

    host::run(DeploymentBuilder::new().manifest(manifest))?;
    Ok(())
}
