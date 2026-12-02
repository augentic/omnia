//! Deployment assembly with and without guest-to-guest linking.

#![cfg(not(target_arch = "wasm32"))]

#[cfg(feature = "link")]
mod enabled;

use anyhow::{Context as _, Result};
use omnia::{DeploymentBuilder, GuestEntry, Manifest, Runtime};

// Read each guest into bytes so it loads at boot, not at first use.
async fn boot(guests: &[(&str, &str)]) -> Result<Runtime<()>> {
    boot_with(guests, |builder| builder).await
}

async fn boot_with(
    guests: &[(&str, &str)], configure: impl FnOnce(DeploymentBuilder) -> DeploymentBuilder,
) -> Result<Runtime<()>> {
    let mut manifest = Manifest::new();
    for (name, wasm) in guests {
        let bytes = std::fs::read(wasm).with_context(|| format!("reading {wasm}"))?;
        manifest = manifest.guest(GuestEntry::new(*name, bytes));
    }
    assemble(manifest, configure).await
}

async fn assemble(
    manifest: Manifest, configure: impl FnOnce(DeploymentBuilder) -> DeploymentBuilder,
) -> Result<Runtime<()>> {
    let deployment = configure(DeploymentBuilder::new().manifest(manifest))
        .build::<()>()
        .await
        .context("building deployment")?;
    deployment.assemble(()).await
}

#[cfg(not(feature = "link"))]
#[tokio::test]
async fn unlinked_import() {
    let Err(err) = boot(&[("full", test_programs::LINK_FULL)]).await else {
        panic!("an unresolved guest import must fail at boot")
    };
    let detail = format!("{err:#}");
    assert!(
        detail.contains("omnia-test:link/ops") && detail.contains("not found in the linker"),
        "{detail}"
    );
}
