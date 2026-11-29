//! # Parse
//!
//! Parses the runtime macro token stream input into structured values.

use proc_macro2::Span;
use quote::ToTokens;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Expr, Ident, Path, Result, Token};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Server,
    Command,
}

impl Mode {
    pub fn tokens(self) -> proc_macro2::TokenStream {
        match self {
            Self::Server => quote::quote!(omnia::Mode::Server),
            Self::Command => quote::quote!(omnia::Mode::Command),
        }
    }
}

pub struct Config {
    pub mode: Mode,
    pub host_entries: Vec<HostEntry>,
    // a backend the bundle connects as the package store
    pub package_store: Option<BackendSpec>,
    // set when the deployment is a manifest file rather than inline keys
    pub manifest_file: Option<Expr>,
    pub manifest: ManifestSpec,
}

impl Config {
    fn validate(&self, spans: &KeySpans) -> syn::Result<()> {
        if let (Some(_), Some(inline)) = (spans.manifest, spans.inline) {
            return Err(syn::Error::new(
                inline,
                "`manifest:` and the inline keys (`guests`, `mounts`, `env`, `plugins`) are \
                 mutually exclusive; declare the deployment in the manifest file",
            ));
        }

        if let (Some(_), Some(span)) = (
            &self.package_store,
            self.manifest.plugins.as_ref().and_then(|plugins| plugins.store_span),
        ) {
            return Err(syn::Error::new(
                span,
                "`package_store:` and `store:` both name the package store; a runtime keeps its \
                 packages in one of them",
            ));
        }

        // rows sharing a backend share one connection, so their options must agree.
        // a `match` row is not one of them: it shares only with a row whose match
        // is written identically, which the bundle dedups by the match itself.
        // `package_store:` joins the same check and shares with a plain row of its type
        let mut options_seen = std::collections::HashMap::new();
        for entry in &self.host_entries {
            let BackendSpec::Fixed { backend, options } = &entry.backend else {
                continue;
            };
            record_options(&mut options_seen, backend, options.as_ref(), false)?;
        }
        if let Some(BackendSpec::Fixed { backend, options }) = &self.package_store {
            record_options(&mut options_seen, backend, options.as_ref(), true)?;
        }

        let mut marked: Option<Span> = None;
        for guest in &self.manifest.guests {
            let Some(span) = guest.command_span else {
                continue;
            };
            if self.mode != Mode::Command {
                return Err(syn::Error::new(
                    span,
                    "`command: true` requires `mode: command` (it only routes command mode)",
                ));
            }
            if marked.replace(span).is_some() {
                return Err(syn::Error::new(
                    span,
                    "multiple guests marked `command: true`; at most one guest may be the \
                     command guest",
                ));
            }
        }

        Ok(())
    }
}

// `from_store` is the `package_store:` backend, so a mismatch with a row names
// that key. A `match` is not recorded: it shares by its text, not its type.
fn record_options(
    seen: &mut std::collections::HashMap<String, (Option<String>, bool)>, backend: &Path,
    options: Option<&Expr>, from_store: bool,
) -> syn::Result<()> {
    let key = backend.to_token_stream().to_string();
    let rendered = options.map(|expr| expr.to_token_stream().to_string());
    match seen.entry(key) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert((rendered, from_store));
            Ok(())
        }
        std::collections::hash_map::Entry::Occupied(slot) => {
            let (previous, seen_store) = slot.get();
            if previous == &rendered {
                return Ok(());
            }
            let span = options.map_or_else(|| backend.span(), Spanned::span);
            let message = if from_store || *seen_store {
                "`package_store:` and a `hosts:` row name one backend with connect options \
                 written differently; they share one connection, so the options must be \
                 identical (or omitted on both)"
            } else {
                "hosts rows sharing a backend share one connection; their connect \
                 options must be identical (or omitted on every row)"
            };
            Err(syn::Error::new(span, message))
        }
    }
}

impl Parse for Config {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut mode = Mode::default();
        let mut host_entries = Vec::new();
        let mut package_store = None;
        let mut manifest_file = None;
        let mut manifest = ManifestSpec::default();
        let mut manifest_span: Option<Span> = None;
        let mut inline_span: Option<Span> = None;

        let settings;
        syn::braced!(settings in input);
        let settings = Punctuated::<Opt, Token![,]>::parse_terminated(&settings)?;

        let mut seen: Vec<&'static str> = Vec::new();
        for setting in settings.into_pairs() {
            let Opt { name, span, value } = setting.into_value();
            if seen.contains(&name) {
                return Err(syn::Error::new(span, format!("duplicate `{name}:` key")));
            }
            seen.push(name);
            match value {
                OptValue::Mode(m) => mode = m,
                OptValue::Hosts(h) => host_entries = h,
                OptValue::PackageStore(store) => package_store = Some(store),
                OptValue::Manifest(m) => {
                    manifest_file = Some(m);
                    manifest_span = Some(span);
                }
                OptValue::Guests(g) => {
                    manifest.guests = g;
                    inline_span.get_or_insert(span);
                }
                OptValue::Plugins(p) => {
                    manifest.plugins = Some(*p);
                    inline_span.get_or_insert(span);
                }
                OptValue::Mounts(m) => {
                    manifest.mounts = m;
                    inline_span.get_or_insert(span);
                }
                OptValue::Env(e) => {
                    manifest.env = Some(e);
                    inline_span.get_or_insert(span);
                }
            }
        }

        let config = Self {
            mode,
            host_entries,
            package_store,
            manifest_file,
            manifest,
        };
        config.validate(&KeySpans {
            manifest: manifest_span,
            inline: inline_span,
        })?;
        Ok(config)
    }
}

// kept out of `Config`, since they matter only for diagnostics
struct KeySpans {
    manifest: Option<Span>,
    inline: Option<Span>,
}

// the span lets `Config::parse` reject a duplicate with a pointed diagnostic
struct Opt {
    name: &'static str,
    span: Span,
    value: OptValue,
}

impl Parse for Opt {
    fn parse(input: ParseStream) -> Result<Self> {
        let l = input.lookahead1();
        let (name, span, value) = if l.peek(kw::mode) {
            let key = input.parse::<kw::mode>()?;
            input.parse::<Token![:]>()?;
            ("mode", key.span, OptValue::Mode(parse_mode(input)?))
        } else if l.peek(kw::hosts) {
            let key = input.parse::<kw::hosts>()?;
            input.parse::<Token![:]>()?;
            let list;
            syn::braced!(list in input);
            ("hosts", key.span, OptValue::Hosts(parse_host_entries(&list)?))
        } else if l.peek(kw::package_store) {
            let key = input.parse::<kw::package_store>()?;
            input.parse::<Token![:]>()?;
            ("package_store", key.span, OptValue::PackageStore(parse_backend(input)?))
        } else if l.peek(kw::manifest) {
            let key = input.parse::<kw::manifest>()?;
            input.parse::<Token![:]>()?;
            ("manifest", key.span, OptValue::Manifest(input.parse()?))
        } else if l.peek(kw::guests) {
            let key = input.parse::<kw::guests>()?;
            input.parse::<Token![:]>()?;
            ("guests", key.span, OptValue::Guests(parse_bracketed_list(input)?))
        } else if l.peek(kw::plugins) {
            let key = input.parse::<kw::plugins>()?;
            input.parse::<Token![:]>()?;
            ("plugins", key.span, OptValue::Plugins(Box::new(input.parse()?)))
        } else if l.peek(kw::registries) {
            // the retired top-level key, refused with its new home
            let key = input.parse::<kw::registries>()?;
            return Err(syn::Error::new(
                key.span,
                "`registries:` moved under `plugins:`; write `plugins: { registries: ... }`",
            ));
        } else if l.peek(kw::mounts) {
            let key = input.parse::<kw::mounts>()?;
            input.parse::<Token![:]>()?;
            ("mounts", key.span, OptValue::Mounts(parse_bracketed_list(input)?))
        } else if l.peek(kw::env) {
            let key = input.parse::<kw::env>()?;
            input.parse::<Token![:]>()?;
            ("env", key.span, OptValue::Env(input.parse()?))
        } else {
            return Err(l.error());
        };
        Ok(Self { name, span, value })
    }
}

enum OptValue {
    Mode(Mode),
    Hosts(Vec<HostEntry>),
    PackageStore(BackendSpec),
    Manifest(Expr),
    Guests(Vec<GuestSpec>),
    Plugins(Box<PluginsSpec>),
    Mounts(Vec<MountSpec>),
    Env(EnvSpec),
}

mod kw {
    syn::custom_keyword!(mode);
    syn::custom_keyword!(hosts);
    syn::custom_keyword!(package_store);
    syn::custom_keyword!(manifest);
    syn::custom_keyword!(guests);
    syn::custom_keyword!(plugins);
    syn::custom_keyword!(registries);
    syn::custom_keyword!(mounts);
    syn::custom_keyword!(env);
}

fn parse_mode(input: ParseStream) -> Result<Mode> {
    let ident: Ident = input.parse()?;
    match ident.to_string().as_str() {
        "server" => Ok(Mode::Server),
        "command" => Ok(Mode::Command),
        other => Err(syn::Error::new(
            ident.span(),
            format!("expected `server` or `command`, got `{other}`"),
        )),
    }
}

fn parse_host_entries(input: ParseStream) -> Result<Vec<HostEntry>> {
    Ok(Punctuated::<HostEntry, Token![,]>::parse_terminated(input)?.into_iter().collect())
}

fn parse_bracketed_list<T: Parse>(input: ParseStream) -> Result<Vec<T>> {
    let list;
    syn::bracketed!(list in input);
    Ok(Punctuated::<T, Token![,]>::parse_terminated(&list)?.into_iter().collect())
}

// `Host: Backend(options)` lowers to `Connect::connect_with(options)` in place of
// the env-sourced `Connect::connect()`. `Host: match scrutinee { arm => Backend }`
// connects the one arm the scrutinee selects.
pub struct HostEntry {
    pub host: Path,
    pub backend: BackendSpec,
}

pub enum BackendSpec {
    Fixed { backend: Path, options: Option<Expr> },
    Match { attrs: Vec<Attribute>, scrutinee: Expr, arms: Vec<MatchArm> },
}

pub struct MatchArm {
    pub attrs: Vec<Attribute>,
    pub pat: syn::Pat,
    // `if` guard, split out of `Pat::Guard` so the generated match and the
    // share key both keep it. The pattern's names stay in scope for `options`.
    pub guard: Option<Expr>,
    pub backend: Path,
    pub options: Option<Expr>,
}

impl BackendSpec {
    // fixed rows share by backend path; match rows share when the match is the
    // same, guards, options and `#[cfg]` included
    pub fn share_key(&self) -> String {
        match self {
            Self::Fixed { backend, .. } => format!("fixed {}", backend.to_token_stream()),
            Self::Match {
                attrs,
                scrutinee,
                arms,
            } => {
                let mut key = format!("match {}", scrutinee.to_token_stream());
                for attr in attrs {
                    key.push(' ');
                    key.push_str(&attr.to_token_stream().to_string());
                }
                for arm in arms {
                    for attr in &arm.attrs {
                        key.push(' ');
                        key.push_str(&attr.to_token_stream().to_string());
                    }
                    key.push(' ');
                    key.push_str(&arm.pat.to_token_stream().to_string());
                    if let Some(guard) = &arm.guard {
                        key.push_str(" if ");
                        key.push_str(&guard.to_token_stream().to_string());
                    }
                    key.push(' ');
                    key.push_str(&arm.backend.to_token_stream().to_string());
                    if let Some(options) = &arm.options {
                        key.push(' ');
                        key.push_str(&options.to_token_stream().to_string());
                    }
                }
                key
            }
        }
    }
}

impl Parse for HostEntry {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let host = input.parse::<Path>()?;
        input.parse::<Token![:]>()?;
        let backend = parse_backend(input)?;
        Ok(Self { host, backend })
    }
}

fn parse_backend(input: ParseStream) -> Result<BackendSpec> {
    if !input.peek(Token![match]) {
        let backend = input.parse::<Path>()?;
        let options = parse_options(input)?;
        return Ok(BackendSpec::Fixed { backend, options });
    }

    let Expr::Match(matched) = input.parse::<Expr>()? else {
        return Err(input.error("expected a `match`"));
    };
    if matched.arms.is_empty() {
        return Err(syn::Error::new(
            matched.brace_token.span.join(),
            "a `match` row needs an arm; every arm names a backend",
        ));
    }
    let mut arms = Vec::with_capacity(matched.arms.len());
    for arm in matched.arms {
        let (backend, options) = arm_backend(&arm.body)?;
        // syn 3 stores an arm's `if` guard inside its pattern
        let (pat, guard) = split_guard(arm.pat);
        arms.push(MatchArm {
            attrs: arm.attrs,
            pat,
            guard,
            backend,
            options,
        });
    }
    Ok(BackendSpec::Match {
        attrs: matched.attrs,
        scrutinee: *matched.expr,
        arms,
    })
}

// `Backend(options)` after a backend path. Empty parentheses are refused:
// dropping them is how a row connects from the environment.
fn parse_options(input: ParseStream) -> Result<Option<Expr>> {
    if !input.peek(syn::token::Paren) {
        return Ok(None);
    }
    let args;
    let paren = syn::parenthesized!(args in input);
    if args.is_empty() {
        return Err(syn::Error::new(
            paren.span.join(),
            "empty connect options; drop the `()` to connect from the environment",
        ));
    }
    let expr = args.parse::<Expr>()?;
    if !args.is_empty() {
        return Err(args.error("expected a single connect-options expression"));
    }
    Ok(Some(expr))
}

// `Pat::Guard` is the arm's `if`. The pattern underneath is what the arm matches.
fn split_guard(pat: syn::Pat) -> (syn::Pat, Option<Expr>) {
    match pat {
        syn::Pat::Guard(guard) => (*guard.pat, Some(*guard.guard)),
        other => (other, None),
    }
}

// an arm body is `Backend` or `Backend(options)`, the same two shapes a row has
fn arm_backend(body: &Expr) -> Result<(Path, Option<Expr>)> {
    match body {
        Expr::Path(path) if path.qself.is_none() => Ok((path.path.clone(), None)),
        Expr::Call(call) => call_backend(call),
        other => Err(syn::Error::new(
            other.span(),
            "a match arm names a backend: `Backend` or `Backend(options)`",
        )),
    }
}

fn call_backend(call: &syn::ExprCall) -> Result<(Path, Option<Expr>)> {
    let Expr::Path(path) = &*call.func else {
        return Err(syn::Error::new(
            call.func.span(),
            "a match arm names a backend: `Backend` or `Backend(options)`",
        ));
    };
    if path.qself.is_some() {
        return Err(syn::Error::new(
            path.span(),
            "a match arm names a backend: `Backend` or `Backend(options)`",
        ));
    }
    let mut args = call.args.iter();
    let Some(options) = args.next() else {
        return Err(syn::Error::new(
            call.paren_token.span.join(),
            "empty connect options; drop the `()` to connect from the environment",
        ));
    };
    if args.next().is_some() {
        return Err(syn::Error::new(
            call.paren_token.span.join(),
            "expected a single connect-options expression",
        ));
    }
    Ok((path.path.clone(), Some(options.clone())))
}

// Mirrors the `omnia::Manifest` schema.
#[derive(Default)]
pub struct ManifestSpec {
    pub guests: Vec<GuestSpec>,
    pub mounts: Vec<MountSpec>,
    pub env: Option<EnvSpec>,
    pub plugins: Option<PluginsSpec>,
}

impl ManifestSpec {
    pub const fn is_empty(&self) -> bool {
        self.guests.is_empty()
            && self.mounts.is_empty()
            && self.env.is_none()
            && self.plugins.is_none()
    }
}

pub struct EnvSpec {
    // each a whole variable name, or a prefix that ends in `*`
    pub inherit: Vec<Expr>,
}

impl Parse for EnvSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut inherit = None;
        let span = parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "inherit" => inherit = Some(parse_bracketed_list(value)?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown env key `{other}`; expected `inherit`"),
                    ));
                }
            }
            Ok(())
        })?;
        let inherit = inherit.ok_or_else(|| {
            syn::Error::new(
                span,
                "`env:` block is empty; name the host variables guests see in `inherit`",
            )
        })?;
        Ok(Self { inherit })
    }
}

pub struct PluginsSpec {
    // a leading `~/` expands against `$HOME` at start-up
    pub store: Option<Expr>,
    // the `store:` key, so a refusal beside `package_store:` can point at it
    pub store_span: Option<Span>,
    // the wasm-pkg configuration (TOML), typically an `include_str!`
    pub registries: Option<Expr>,
    // what a guest loaded at run time reaches, within its loader's grants
    pub grants: Option<GrantsSpec>,
}

impl Parse for PluginsSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut store = None;
        let mut store_span = None;
        let mut registries = None;
        let mut grants = None;
        let span = parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "store" => {
                    store_span = Some(key.span());
                    store = Some(value.parse()?);
                }
                "registries" => registries = Some(value.parse()?),
                "grants" => grants = Some(value.parse()?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown plugins key `{other}`; expected `store`, `registries`, or \
                             `grants`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;
        if store.is_none() && registries.is_none() && grants.is_none() {
            return Err(syn::Error::new(
                span,
                "`plugins:` block is empty; name a `store`, a `registries` configuration, or \
                 `grants`",
            ));
        }
        Ok(Self {
            store,
            store_span,
            registries,
            grants,
        })
    }
}

// Hands each key and the stream at its value to `field`, refusing repeats;
// returns the brace span for missing-key diagnostics.
fn parse_kv_block(
    input: ParseStream, mut field: impl FnMut(&Ident, ParseStream) -> Result<()>,
) -> Result<Span> {
    let content;
    let brace = syn::braced!(content in input);
    let mut seen: Vec<String> = Vec::new();
    while !content.is_empty() {
        let key: Ident = content.parse()?;
        let name = key.to_string();
        if seen.contains(&name) {
            return Err(syn::Error::new(key.span(), format!("duplicate `{name}:` key")));
        }
        seen.push(name);
        content.parse::<Token![:]>()?;
        field(&key, &content)?;
        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    Ok(brace.span.join())
}

pub struct GuestSpec {
    pub source: GuestSource,
    pub routes: GuestRoutesSpec,
    pub command: bool,
    // for cross-key diagnostics
    pub command_span: Option<Span>,
    // decoded from its `sha256:<hex>` literal
    pub digest: Option<[u8; DIGEST_LEN]>,
    // absent, the guest reaches everything
    pub grants: Option<GrantsSpec>,
}

impl Parse for GuestSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut path: Option<Expr> = None;
        let mut package: Option<(Expr, Span)> = None;
        let mut name = None;
        let mut routes = GuestRoutesSpec::default();
        let mut command = false;
        let mut command_span = None;
        let mut digest = None;
        let mut grants = None;

        let span = parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "path" => path = Some(parse_embeddable(value)?),
                "package" => package = Some((value.parse()?, key.span())),
                "name" => name = Some(value.parse()?),
                "routes" => routes = value.parse()?,
                "command" => {
                    let lit: syn::LitBool = value.parse()?;
                    command = lit.value();
                    command_span = command.then(|| key.span());
                }
                "digest" => digest = Some(parse_digest(value)?),
                "grants" => grants = Some(value.parse()?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown guest key `{other}`; expected `path` or `package`, `name`, \
                             `routes`, `command`, `digest`, or `grants`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;

        let source = match (path, package) {
            (Some(_), Some((_, span))) => {
                return Err(syn::Error::new(
                    span,
                    "`path:` and `package:` are mutually exclusive; a guest has one source",
                ));
            }
            (Some(path), None) => GuestSource::Embedded { path, name },
            (None, Some((reference, _))) => GuestSource::Package { reference, name },
            (None, None) => {
                return Err(syn::Error::new(span, "guest entry is missing `path` (or `package`)"));
            }
        };

        Ok(Self {
            source,
            routes,
            command,
            command_span,
            digest,
            grants,
        })
    }
}

// `include_bytes!` takes a literal or a macro expanding to one; anything else
// is refused here, where the diagnostic can name the key
fn parse_embeddable(input: ParseStream) -> Result<Expr> {
    let expr: Expr = input.parse()?;
    match &expr {
        Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(_),
            ..
        })
        | Expr::Macro(_) => Ok(expr),
        other => Err(syn::Error::new(
            other.span(),
            "`path:` is embedded with `include_bytes!`, so it must be a string literal or a \
             macro such as `concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/guest.wasm\")`",
        )),
    }
}

const DIGEST_LEN: usize = 32;

// a malformed pin is refused here, pointed at the key, rather than at start-up
fn parse_digest(input: ParseStream) -> Result<[u8; DIGEST_LEN]> {
    let lit: syn::LitStr = input.parse()?;
    let value = lit.value();
    let malformed = |detail: &str| {
        syn::Error::new(
            lit.span(),
            format!("`digest:` must be `sha256:<{} hex characters>`: {detail}", DIGEST_LEN * 2),
        )
    };
    let hex = value.strip_prefix("sha256:").ok_or_else(|| malformed("missing `sha256:`"))?;
    if hex.len() != DIGEST_LEN * 2 {
        return Err(malformed(&format!("got {} hex characters", hex.len())));
    }
    let mut bytes = [0; DIGEST_LEN];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (byte, &[high, low]) in bytes.iter_mut().zip(pairs) {
        let (Some(high), Some(low)) = (nibble(high), nibble(low)) else {
            return Err(malformed("not hexadecimal"));
        };
        *byte = (high << 4) | low;
    }
    Ok(bytes)
}

const fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

pub enum GuestSource {
    // embedded with `include_bytes!`, so `path` is a string literal or a macro
    // such as `concat!(env!(..), ..)`, and the file's stem names the guest
    // unless `name` does
    Embedded { path: Expr, name: Option<Expr> },
    // fetched at the guest's first use, and named by the reference without its
    // version unless `name` does
    Package { reference: Expr, name: Option<Expr> },
}

pub struct MountSpec {
    pub name: Expr,
    pub path: Expr,
    pub writable: Option<Expr>,
}

impl Parse for MountSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut name = None;
        let mut path = None;
        let mut writable = None;

        let span = parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "name" => name = Some(value.parse()?),
                "path" => path = Some(value.parse()?),
                "writable" => writable = Some(value.parse()?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown mount key `{other}`; expected `name`, `path`, or `writable`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;

        let missing = |key| syn::Error::new(span, format!("mount entry is missing `{key}`"));
        Ok(Self {
            name: name.ok_or_else(|| missing("name"))?,
            path: path.ok_or_else(|| missing("path"))?,
            writable,
        })
    }
}

// The containing guest is every route's implicit target.
#[derive(Default)]
pub struct GuestRoutesSpec {
    pub http: Vec<Expr>,
    pub messaging: Vec<Expr>,
    pub websocket: Vec<Expr>,
}

impl Parse for GuestRoutesSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut routes = Self::default();

        parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "http" => routes.http = parse_bracketed_list(value)?,
                "messaging" => routes.messaging = parse_bracketed_list(value)?,
                "websocket" => routes.websocket = parse_bracketed_list(value)?,
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown route trigger `{other}`; expected `http`, `messaging`, or \
                             `websocket`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;

        Ok(routes)
    }
}

// An omitted list grants nothing, as a manifest's grants table does.
#[derive(Default)]
pub struct GrantsSpec {
    pub env: Vec<Expr>,
    pub mounts: Vec<Expr>,
    pub hosts: Vec<Expr>,
    pub guests: Vec<Expr>,
    pub interfaces: Vec<Expr>,
}

impl Parse for GrantsSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut grants = Self::default();

        parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "env" => grants.env = parse_bracketed_list(value)?,
                "mounts" => grants.mounts = parse_bracketed_list(value)?,
                "hosts" => grants.hosts = parse_bracketed_list(value)?,
                "guests" => grants.guests = parse_bracketed_list(value)?,
                "interfaces" => grants.interfaces = parse_bracketed_list(value)?,
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown grants key `{other}`; expected `env`, `mounts`, `hosts`, \
                             `guests`, or `interfaces`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;

        Ok(grants)
    }
}
