//! Deployment assembly with and without guest-to-guest linking.

#![cfg(not(target_arch = "wasm32"))]

#[cfg(feature = "link")]
mod enabled;

use anyhow::{Context as _, Result};
#[cfg(feature = "link")]
use omnia::Host;
use omnia::{Deployment, DeploymentBuilder, GuestEntry, Manifest, Runtime};

// Read each guest into bytes so it loads at boot, not at first use.
async fn boot(guests: &[(&str, &str)]) -> Result<Runtime<()>> {
    boot_with(guests, |builder| builder).await
}

async fn boot_with(
    guests: &[(&str, &str)], configure: impl FnOnce(DeploymentBuilder) -> DeploymentBuilder,
) -> Result<Runtime<()>> {
    assemble(embedded_manifest(guests)?, configure).await
}

#[cfg(feature = "link")]
async fn boot_host<H: Host<()>>(guests: &[(&str, &str)]) -> Result<Runtime<()>> {
    assemble_with(
        embedded_manifest(guests)?,
        |builder| builder,
        |deployment| {
            deployment.host::<H>()?;
            Ok(())
        },
    )
    .await
}

fn embedded_manifest(guests: &[(&str, &str)]) -> Result<Manifest> {
    guests.iter().try_fold(Manifest::new(), |manifest, &(name, wasm)| {
        let bytes = std::fs::read(wasm).with_context(|| format!("reading {wasm}"))?;
        Ok(manifest.guest(GuestEntry::new(name, bytes)))
    })
}

async fn assemble(
    manifest: Manifest, configure: impl FnOnce(DeploymentBuilder) -> DeploymentBuilder,
) -> Result<Runtime<()>> {
    assemble_with(manifest, configure, |_| Ok(())).await
}

async fn assemble_with(
    manifest: Manifest, configure: impl FnOnce(DeploymentBuilder) -> DeploymentBuilder,
    link: impl FnOnce(&mut Deployment<()>) -> Result<()>,
) -> Result<Runtime<()>> {
    let mut deployment = configure(DeploymentBuilder::new().manifest(manifest))
        .build::<()>()
        .await
        .context("building deployment")?;
    link(&mut deployment)?;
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
