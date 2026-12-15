//! # Codegen for the runtime macro.
//!
//! Generates the token stream fragments required to expand the runtime macro.

use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, format_ident, quote};
use syn::{Expr, ExprMatch, Ident, Path};

use crate::runtime::parse::{
    BackendSpec, Config, GrantMount, GrantsSpec, GuestGrants, GuestSource, HostEntry, ManifestSpec,
};

// the bundle's type, and the items that define it
pub fn emit_backends(host_entries: &[HostEntry]) -> (TokenStream, TokenStream) {
    // order-preserving dedup: a backend shared by non-adjacent hosts must not
    // emit two fields. fixed rows share by path (parse validation made their
    // options agree); a match shares only with the same match
    let mut specs: Vec<&BackendSpec> = Vec::new();
    let mut slots: Vec<usize> = Vec::with_capacity(host_entries.len());
    for entry in host_entries {
        let key = entry.backend.share_key();
        let found = specs.iter().position(|spec| spec.share_key() == key);
        slots.push(found.unwrap_or_else(|| {
            specs.push(&entry.backend);
            specs.len() - 1
        }));
    }

    if specs.is_empty() {
        return (quote! { () }, quote! {});
    }

    // positional, so two backends sharing a type name never share a field
    let idents: Vec<Ident> = Vec::from_fn(specs.len(), |slot| format_ident!("backend_{slot}"));
    let enums: Vec<TokenStream> = specs
        .iter()
        .enumerate()
        .filter_map(|(slot, spec)| match spec {
            BackendSpec::Match { matched, backends } => {
                Some(emit_match_enum(slot, matched, backends))
            }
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
            }

            #(#host_impls)*
        },
    )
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
        BackendSpec::Match { matched, backends } => {
            let name = match_enum(slot);
            let scrutinee = &matched.expr;
            let arms = matched.arms.iter().zip(backends).enumerate().map(
                |(index, (arm, (backend, options)))| {
                    let variant = format_ident!("Arm{index}");
                    let attrs = &arm.attrs;
                    let pat = &arm.pat;
                    let connect = fixed_connect(backend, options.as_ref());
                    quote! {
                        #(#attrs)*
                        #pat => #name::#variant(#connect.await?),
                    }
                },
            );
            quote! {
                async {
                    Ok::<_, omnia::anyhow::Error>(match #scrutinee {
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
fn emit_match_enum(
    slot: usize, matched: &ExprMatch, backends: &[(Path, Option<Expr>)],
) -> TokenStream {
    let name = match_enum(slot);
    let variants =
        matched.arms.iter().zip(backends).enumerate().map(|(index, (arm, (backend, _)))| {
            let variant = format_ident!("Arm{index}");
            let attrs = &arm.attrs;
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
        BackendSpec::Match { matched, .. } => {
            let name = match_enum(slot);
            let arms = matched.arms.iter().enumerate().map(|(index, arm)| {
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
pub fn emit_manifest(config: &Config) -> Option<TokenStream> {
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
        let paths = plugins.paths.as_ref().map(|paths| {
            quote! {
                .plugin_paths(::std::vec::Vec::<::std::string::String>::from([
                    #(::std::string::String::from(#paths)),*
                ]))
            }
        });
        let grants = plugins.grants.as_ref().map(|grants| {
            let grants = emit_grants(grants);
            quote! { .plugin_grants(#grants) }
        });
        quote! {
            #store
            #registries
            #paths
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
        let grants = match &guest.grants {
            GuestGrants::All => quote! { omnia::Grants::all() },
            GuestGrants::Table(grants) => emit_grants(grants),
        };
        quote! {
            .guest(
                #entry
                    #(.route_http(#http))*
                    #(.route_messaging(#messaging))*
                    #(.route_websocket(#websocket))*
                    #command
                    #digest
                    .grants(#grants)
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

// One call per name, so an empty list infers no element type. The binding is
// `mixed_site`, so no expression of the invocation can name it.
fn emit_grants(grants: &GrantsSpec) -> TokenStream {
    let env = &grants.env;
    let built = Ident::new("grants", Span::mixed_site());
    let mounts = grants.mounts.iter().map(|GrantMount { name, writable }| {
        let read_only = quote! { #built.mounts([#name]) };
        let granted = writable.as_ref().map_or_else(
            || read_only.clone(),
            |writable| {
                quote! {
                    if #writable { #built.writable_mounts([#name]) } else { #read_only }
                }
            },
        );
        quote! { let #built = #granted; }
    });
    let hosts = &grants.hosts;
    let guests = &grants.guests;
    let interfaces = &grants.interfaces;
    quote! {{
        let #built = omnia::Grants::none()
            #(.env([#env]))*;
        #(#mounts)*
        #built
            #(.hosts([#hosts]))*
            #(.guests([#guests]))*
            #(.interfaces([#interfaces]))*
    }}
}

// no call is emitted for a key the invocation omits
pub fn emit_main_options(config: &Config, has_manifest: bool) -> TokenStream {
    let mode = config.mode.tokens();
    let manifest = has_manifest.then(|| quote! { .manifest(manifest()) });

    quote! {
        omnia::MainOptions::new(#mode)
            .program_name(env!("CARGO_PKG_NAME"))
            #manifest
    }
}
