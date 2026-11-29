//! # Codegen for the runtime macro.
//!
//! Generates the token stream fragments required to expand the runtime macro.

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::{Expr, Ident, Path};

use crate::runtime::parse::{
    BackendSpec, Config, GrantsSpec, GuestSource, HostEntry, ManifestSpec, MatchArm, Mode,
};

// Token fragments needed to expand the runtime macro.
pub struct Codegen {
    pub mode: Mode,
    pub host_types: Vec<Path>,
    pub backends_ty: TokenStream,
    pub backends_def: TokenStream,
    pub main_options: TokenStream,
    // absent when the invocation declares neither `manifest:` nor inline manifest keys
    pub manifest: Option<TokenStream>,
}

impl From<&Config> for Codegen {
    fn from(config: &Config) -> Self {
        let host_entries = &config.host_entries;
        let host_types: Vec<Path> = host_entries.iter().map(|entry| entry.host.clone()).collect();

        let (backends_ty, backends_def) =
            emit_backends(host_entries, config.package_store.as_ref());

        let manifest = emit_manifest(config);
        let main_options = emit_main_options(config, manifest.is_some());

        Self {
            mode: config.mode,
            host_types,
            backends_ty,
            backends_def,
            main_options,
            manifest,
        }
    }
}

fn emit_backends(
    host_entries: &[HostEntry], package_store: Option<&BackendSpec>,
) -> (TokenStream, TokenStream) {
    // order-preserving dedup: a backend shared by non-adjacent hosts must not
    // emit two fields. fixed rows share by path (parse validation made their
    // options agree); a match shares only with the same match. the package
    // store joins the same dedup, so a row of its type shares its field
    let mut specs: Vec<&BackendSpec> = Vec::new();
    let mut slots: Vec<usize> = Vec::with_capacity(host_entries.len());
    for entry in host_entries {
        slots.push(share_slot(&mut specs, &entry.backend));
    }
    let store_slot = package_store.map(|spec| share_slot(&mut specs, spec));

    if specs.is_empty() {
        return (quote! { () }, quote! {});
    }

    // positional, so two backends sharing a type name never share a field
    let idents: Vec<Ident> = Vec::from_fn(specs.len(), |slot| format_ident!("backend_{slot}"));
    let enums: Vec<TokenStream> = specs
        .iter()
        .enumerate()
        .filter_map(|(slot, spec)| match spec {
            BackendSpec::Match { arms, .. } => Some(emit_match_enum(slot, arms)),
            BackendSpec::Fixed { .. } => None,
        })
        .collect();
    let types: Vec<TokenStream> =
        specs.iter().enumerate().map(|(slot, spec)| field_ty(slot, spec)).collect();
    let connects: Vec<TokenStream> =
        specs.iter().enumerate().map(|(slot, spec)| connect_expr(slot, spec)).collect();
    let host_impls: Vec<TokenStream> = host_entries
        .iter()
        .zip(&slots)
        .map(|(entry, slot)| host_impl(&entry.host, &idents[*slot], *slot, &entry.backend))
        .collect();
    let store_method = package_store.zip(store_slot).map(|(spec, slot)| {
        let value = store_value(slot, spec, &idents[slot]);
        quote! {
            fn package_store(
                &self,
            ) -> ::std::option::Option<::std::sync::Arc<dyn omnia::PackageStore>> {
                ::std::option::Option::Some(#value)
            }
        }
    });

    (
        quote! { Backends },
        quote! {
            use omnia::Connect;

            #(#enums)*

            #[derive(Clone)]
            struct Backends {#(
                #idents: #types,
            )*}

            impl omnia::ConnectAll for Backends {
                async fn connect() -> Result<Self> {
                    let (#(#idents,)*) = tokio::try_join!(
                        #(#connects,)*
                    )?;
                    Ok(Self { #(#idents,)* })
                }

                #store_method
            }

            #(#host_impls)*
        },
    )
}

// the connected backend, erased, so the deployment can keep packages in it
fn store_value(slot: usize, spec: &BackendSpec, field: &Ident) -> TokenStream {
    match spec {
        BackendSpec::Fixed { .. } => quote! { ::std::sync::Arc::new(self.#field.clone()) },
        BackendSpec::Match { arms, .. } => {
            let name = match_enum(slot);
            let arms = arms.iter().enumerate().map(|(index, arm)| {
                let variant = format_ident!("Arm{index}");
                let attrs = &arm.attrs;
                quote! {
                    #(#attrs)*
                    #name::#variant(backend) => {
                        let store: ::std::sync::Arc<dyn omnia::PackageStore> =
                            ::std::sync::Arc::new(backend.clone());
                        store
                    },
                }
            });
            quote! {
                match &self.#field {
                    #(#arms)*
                }
            }
        }
    }
}

fn share_slot<'a>(specs: &mut Vec<&'a BackendSpec>, spec: &'a BackendSpec) -> usize {
    let key = spec.share_key();
    specs.iter().position(|seen| seen.share_key() == key).unwrap_or_else(|| {
        specs.push(spec);
        specs.len() - 1
    })
}

fn field_ty(slot: usize, spec: &BackendSpec) -> TokenStream {
    match spec {
        BackendSpec::Fixed { backend, .. } => quote! { #backend },
        BackendSpec::Match { .. } => {
            let name = match_enum(slot);
            quote! { #name }
        }
    }
}

// `Host: Backend(options)` compiles the options in; a bare row connects from
// the environment. A match connects inside the arm it takes, so the other
// arm's options expression does not run
fn connect_expr(slot: usize, spec: &BackendSpec) -> TokenStream {
    match spec {
        BackendSpec::Fixed { backend, options } => fixed_connect(backend, options.as_ref()),
        BackendSpec::Match {
            attrs,
            scrutinee,
            arms,
        } => {
            let name = match_enum(slot);
            let arms = arms.iter().enumerate().map(|(index, arm)| {
                let variant = format_ident!("Arm{index}");
                let attrs = &arm.attrs;
                let pat = &arm.pat;
                let guard = arm.guard.as_ref().map(|guard| quote!(if #guard));
                let connect = fixed_connect(&arm.backend, arm.options.as_ref());
                quote! {
                    #(#attrs)*
                    #pat #guard => #name::#variant(#connect.await?),
                }
            });
            quote! {
                async {
                    Ok::<_, omnia::anyhow::Error>(#(#attrs)* match #scrutinee {
                        #(#arms)*
                    })
                }
            }
        }
    }
}

fn fixed_connect(backend: &Path, options: Option<&Expr>) -> TokenStream {
    options.map_or_else(
        || quote! { <#backend as Connect>::connect() },
        |options| quote! { <#backend as Connect>::connect_with(#options) },
    )
}

// one variant per arm; an arm's `#[cfg]` is copied onto the variant, so a
// feature that drops the arm drops the variant with it
fn emit_match_enum(slot: usize, arms: &[MatchArm]) -> TokenStream {
    let name = match_enum(slot);
    let variants = arms.iter().enumerate().map(|(index, arm)| {
        let variant = format_ident!("Arm{index}");
        let attrs = &arm.attrs;
        let backend = &arm.backend;
        quote! {
            #(#attrs)*
            #variant(#backend),
        }
    });
    quote! {
        #[derive(Clone)]
        enum #name {#(
            #variants
        )*}
    }
}

fn match_enum(slot: usize) -> Ident {
    format_ident!("Backend{slot}")
}

// `&mut self.field` coerces to every carrier's `HostCtx::Borrow`, and so does
// each arm of a match over that field, so the macro never names a client method
fn host_impl(host: &Path, field: &Ident, slot: usize, spec: &BackendSpec) -> TokenStream {
    let body = match spec {
        BackendSpec::Fixed { .. } => quote! { &mut self.#field },
        BackendSpec::Match { arms, .. } => {
            let name = match_enum(slot);
            let arms = arms.iter().enumerate().map(|(index, arm)| {
                let variant = format_ident!("Arm{index}");
                let attrs = &arm.attrs;
                quote! {
                    #(#attrs)*
                    #name::#variant(backend) => backend,
                }
            });
            quote! {
                match &mut self.#field {
                    #(#arms)*
                }
            }
        }
    };
    quote! {
        impl omnia::Provides<#host> for Backends {
            fn borrow(&mut self) -> <#host as omnia::HostCtx>::Borrow<'_> {
                #body
            }
        }
    }
}

// `Path` for a `manifest:` expression, `Inline` for the inline keys
fn emit_manifest(config: &Config) -> Option<TokenStream> {
    if let Some(expr) = &config.manifest_file {
        return Some(quote! {
            omnia::ManifestSource::Path(::std::path::PathBuf::from(#expr))
        });
    }
    if config.manifest.is_empty() {
        return None;
    }

    let builder = emit_manifest_builder(&config.manifest);
    Some(quote! {
        omnia::ManifestSource::Inline(#builder)
    })
}

fn emit_manifest_builder(manifest: &ManifestSpec) -> TokenStream {
    // the registries expression is the configuration's contents, compiled in
    let plugins = manifest.plugins.as_ref().map(|plugins| {
        let store = plugins.store.as_ref().map(|path| {
            quote! {
                .store(::std::path::PathBuf::from(#path))
            }
        });
        let registries = plugins.registries.as_ref().map(|config| {
            quote! {
                .registries(omnia::RegistryConfig::contents(#config))
            }
        });
        let grants = plugins.grants.as_ref().map(|grants| {
            let grants = emit_grants(grants);
            quote! { .plugin_grants(#grants) }
        });
        quote! {
            #store
            #registries
            #grants
        }
    });

    // unless the guest names itself, an embedded component is named by its
    // path's stem and a package by its reference without the version
    let guests = manifest.guests.iter().map(|guest| {
        let entry = match &guest.source {
            GuestSource::Embedded { path, name: None } => {
                quote! { omnia::GuestEntry::embedded(#path, include_bytes!(#path)) }
            }
            GuestSource::Embedded {
                path,
                name: Some(name),
            } => {
                quote! { omnia::GuestEntry::new(#name, include_bytes!(#path)) }
            }
            GuestSource::Package {
                reference,
                name: None,
            } => {
                quote! { omnia::GuestEntry::package(#reference) }
            }
            GuestSource::Package {
                reference,
                name: Some(name),
            } => {
                quote! { omnia::GuestEntry::new(#name, omnia::SourceSpec::package(#reference)) }
            }
        };
        let http = &guest.routes.http;
        let messaging = &guest.routes.messaging;
        let websocket = &guest.routes.websocket;
        let command = guest.command.then(|| quote! { .command() });
        // validated at parse; lands as the bytes it decodes to
        let digest = guest.digest.as_ref().map(|bytes| {
            let bytes = bytes.iter();
            quote! { .digest(omnia::Digest::from([#(#bytes),*])) }
        });
        let grants = guest.grants.as_ref().map(|grants| {
            let grants = emit_grants(grants);
            quote! { .grants(#grants) }
        });
        quote! {
            .guest(
                #entry
                    #(.route_http(#http))*
                    #(.route_messaging(#messaging))*
                    #(.route_websocket(#websocket))*
                    #command
                    #digest
                    #grants
            )
        }
    });

    let mounts = manifest.mounts.iter().map(|mount| {
        let name = &mount.name;
        let path = &mount.path;
        let writable =
            mount.writable.as_ref().map_or_else(|| quote!(false), ToTokens::to_token_stream);
        quote! {
            .mounts([omnia::Mount {
                name: ::std::string::String::from(#name),
                path: ::std::path::PathBuf::from(#path),
                writable: #writable,
            }])
        }
    });

    // one call per name, so an empty list infers no element type
    let inherit = manifest.env.iter().flat_map(|env| &env.inherit);
    let inherit = quote! { #(.inherit([#inherit]))* };

    quote! {
        omnia::Manifest::new()
            #plugins
            #(#guests)*
            #(#mounts)*
            #inherit
    }
}

// one call per name, so an empty list infers no element type
fn emit_grants(grants: &GrantsSpec) -> TokenStream {
    let env = &grants.env;
    let mounts = &grants.mounts;
    let hosts = &grants.hosts;
    let guests = &grants.guests;
    let interfaces = &grants.interfaces;
    quote! {
        omnia::Grants::none()
            #(.env([#env]))*
            #(.mounts([#mounts]))*
            #(.hosts([#hosts]))*
            #(.guests([#guests]))*
            #(.interfaces([#interfaces]))*
    }
}

// no call is emitted for a key the invocation omits
fn emit_main_options(config: &Config, has_manifest: bool) -> TokenStream {
    let mode = config.mode.tokens();
    let manifest = has_manifest.then(|| quote! { .manifest(manifest()) });

    quote! {
        omnia::MainOptions::new(#mode)
            .program_name(env!("CARGO_PKG_NAME"))
            #manifest
    }
}
