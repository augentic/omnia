//! # Runtime macro configuration and expansion
//!
//! Parses `runtime!({ ... })` and expands it into a complete runtime module.

mod codegen;
mod parse;

use proc_macro2::TokenStream;
use quote::quote;

use crate::runtime::codegen::{emit_backends, emit_main_options, emit_manifest};
pub use crate::runtime::parse::Config;

pub fn expand(config: &Config) -> TokenStream {
    let host_types = config.host_entries.iter().map(|entry| &entry.host).collect::<Vec<_>>();
    let (backends_ty, backends_def) = emit_backends(&config.host_entries);
    let manifest = emit_manifest(config);
    let main_options = emit_main_options(config, manifest.is_some());
    let mode = config.mode.tokens();
    let manifest = manifest
        .unwrap_or_else(|| quote! { omnia::ManifestSource::Inline(omnia::Manifest::new()) });

    quote! {
        mod runtime {
            // every path resolves through the facade, the embedder's one dependency
            use omnia::anyhow::Result;
            use omnia::futures::future;
            use omnia::tokio;
            use super::*;

            #backends_def

            /// This runtime's host wiring, generic over the bundle carrying
            /// its hosts' contexts.
            ///
            /// `main` and `run` drive it over the compiled-in bundle. A test
            /// drives it over its own through
            /// `omnia_test::host::Deployment::run_with`.
            pub struct Hooks;

            impl<B> omnia::Wiring<B> for Hooks
            where
                B: omnia::Backends,
                #(B: omnia::Provides<#host_types>,)*
            {
                fn link(deployment: &mut omnia::Deployment<B>) -> Result<()> {
                    #(deployment.host::<#host_types>()?;)*
                    Ok(())
                }

                async fn serve(runtime: &omnia::Runtime<B>) -> Result<()> {
                    // capability hosts resolve at once through `Host::run`'s no-op default
                    let servers: Vec<future::BoxFuture<'_, Result<()>>> = vec![
                        #(
                            Box::pin(<#host_types as omnia::Host<B>>::run(runtime)),
                        )*
                    ];
                    future::try_join_all(servers).await?;
                    Ok(())
                }
            }

            /// The deployment compiled in here, for a test to overlay.
            ///
            /// It is the `manifest:` file or the inline manifest keys, and an
            /// empty manifest when neither is declared.
            pub fn manifest() -> omnia::ManifestSource {
                #manifest
            }

            /// Entry point: run the compiled-in deployment through this
            /// runtime's hosts and backends (raw argv passthrough for a
            /// command deployment compiled in here, otherwise the standard
            /// `run` grammar).
            #[tokio::main]
            pub async fn main() -> ::std::process::ExitCode {
                omnia::main::<#backends_ty, Hooks>(#main_options).await
            }

            /// Run one deployment through this runtime's hosts and backends,
            /// blocking until the guest completes.
            #[tokio::main]
            pub async fn run(builder: omnia::DeploymentBuilder) -> Result<omnia::ExitStatus> {
                let deployment = builder.mode(#mode).build::<#backends_ty>().await?;
                omnia::run::<#backends_ty, Hooks>(deployment).await
            }
        }

        #[allow(unused_imports, reason = "a nested-module invocation uses only some re-exports")]
        pub use runtime::{Hooks, main, manifest, run};
    }
}
