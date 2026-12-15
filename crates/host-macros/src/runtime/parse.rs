//! # Parse
//!
//! Parses the runtime macro token stream input into structured values.

use proc_macro2::Span;
use quote::ToTokens;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, ExprMatch, ExprPath, Ident, Path, Result, Token};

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

        // rows sharing a backend share one connection, so their options must agree.
        // a `match` row is not one of them: it shares only with a row whose match
        // is written identically, which the bundle dedups by the match itself
        let mut options_seen: std::collections::HashMap<String, Option<String>> =
            std::collections::HashMap::new();
        for entry in &self.host_entries {
            let BackendSpec::Fixed { backend, options } = &entry.backend else {
                continue;
            };
            let key = backend.to_token_stream().to_string();
            let rendered = options.as_ref().map(|expr| expr.to_token_stream().to_string());
            if *options_seen.entry(key).or_insert_with(|| rendered.clone()) != rendered {
                let span = options.as_ref().map_or_else(|| backend.span(), Spanned::span);
                return Err(syn::Error::new(
                    span,
                    "hosts rows sharing a backend share one connection; their connect \
                     options must be identical (or omitted on every row)",
                ));
            }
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

impl Parse for Config {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut mode = Mode::default();
        let mut host_entries = Vec::new();
        let mut manifest_file = None;
        let mut manifest = ManifestSpec::default();
        let mut spans = KeySpans::default();

        parse_kv_block(input, |key, value| {
            let span = key.span();
            match key.to_string().as_str() {
                "mode" => mode = parse_mode(value)?,
                "hosts" => host_entries = parse_host_entries(value)?,
                "manifest" => {
                    manifest_file = Some(value.parse()?);
                    spans.manifest = Some(span);
                }
                "guests" => {
                    manifest.guests = parse_bracketed_list(value)?;
                    spans.inline.get_or_insert(span);
                }
                "mounts" => {
                    manifest.mounts = parse_bracketed_list(value)?;
                    spans.inline.get_or_insert(span);
                }
                "env" => {
                    manifest.env = Some(value.parse()?);
                    spans.inline.get_or_insert(span);
                }
                "plugins" => {
                    manifest.plugins = Some(value.parse()?);
                    spans.inline.get_or_insert(span);
                }
                "registries" => {
                    return Err(syn::Error::new(
                        span,
                        "`registries:` moved under `plugins:`; write `plugins: { registries: ... }`",
                    ));
                }
                other => {
                    return Err(syn::Error::new(
                        span,
                        format!(
                            "unknown runtime key `{other}`; expected `mode`, `hosts`, `manifest`, \
                             `guests`, `mounts`, `env`, or `plugins`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;

        let config = Self {
            mode,
            host_entries,
            manifest_file,
            manifest,
        };
        config.validate(&spans)?;
        Ok(config)
    }
}

// kept out of `Config`, since they matter only for diagnostics
#[derive(Default)]
struct KeySpans {
    manifest: Option<Span>,
    inline: Option<Span>,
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
    let list;
    syn::braced!(list in input);
    Ok(Punctuated::<HostEntry, Token![,]>::parse_terminated(&list)?.into_iter().collect())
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
    // `backends[i]` is what arm `i` of `matched` names
    Match { matched: ExprMatch, backends: Vec<(Path, Option<Expr>)> },
}

impl BackendSpec {
    // fixed rows share by backend path; match rows share when the match is the
    // same, guards, options and `#[cfg]` included
    pub fn share_key(&self) -> String {
        match self {
            Self::Fixed { backend, .. } => format!("fixed {}", backend.to_token_stream()),
            Self::Match { matched, .. } => matched.to_token_stream().to_string(),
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

    let Expr::Match(mut matched) = input.parse::<Expr>()? else {
        return Err(input.error("expected a `match`"));
    };
    if let Some(attr) = matched.attrs.first() {
        return Err(syn::Error::new_spanned(attr, "a `match` row takes no inner attribute"));
    }
    if matched.arms.is_empty() {
        return Err(syn::Error::new(
            matched.brace_token.span.join(),
            "a `match` row needs an arm; every arm names a backend",
        ));
    }
    let backends = matched.arms.iter().map(|arm| arm_backend(&arm.body)).collect::<Result<_>>()?;

    // drop arm commas from the share key, which the printer separates itself
    for arm in &mut matched.arms {
        arm.comma = None;
    }
    Ok(BackendSpec::Match { matched, backends })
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

// an arm body is `Backend` or `Backend(options)`, the same two shapes a row has
fn arm_backend(body: &Expr) -> Result<(Path, Option<Expr>)> {
    let (func, call) = match body {
        Expr::Call(call) => (&*call.func, Some(call)),
        other => (other, None),
    };
    let Expr::Path(ExprPath {
        qself: None, path, ..
    }) = func
    else {
        return Err(syn::Error::new(
            func.span(),
            "a match arm names a backend: `Backend` or `Backend(options)`",
        ));
    };
    let Some(call) = call else {
        return Ok((path.clone(), None));
    };

    let mut args = call.args.iter();
    match (args.next(), args.next()) {
        (Some(options), None) => Ok((path.clone(), Some(options.clone()))),
        (None, _) => Err(syn::Error::new(
            call.paren_token.span.join(),
            "empty connect options; drop the `()` to connect from the environment",
        )),
        (Some(_), Some(_)) => Err(syn::Error::new(
            call.paren_token.span.join(),
            "expected a single connect-options expression",
        )),
    }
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
    // the wasm-pkg configuration (TOML), typically an `include_str!`
    pub registries: Option<Expr>,
    pub paths: Option<Vec<Expr>>,
    // what a guest loaded at run time reaches, within its loader's grants
    pub grants: Option<GrantsSpec>,
}

impl Parse for PluginsSpec {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut store = None;
        let mut registries = None;
        let mut paths = None;
        let mut grants = None;
        let span = parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "store" => store = Some(value.parse()?),
                "registries" => registries = Some(value.parse()?),
                "paths" => paths = Some(parse_bracketed_list(value)?),
                "grants" => grants = Some(value.parse()?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown plugins key `{other}`; expected `store`, `registries`, \
                             `paths`, or `grants`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;
        if store.is_none() && registries.is_none() && paths.is_none() && grants.is_none() {
            return Err(syn::Error::new(
                span,
                "`plugins:` block is empty; set `store`, `registries`, `paths`, or `grants`",
            ));
        }
        Ok(Self {
            store,
            registries,
            paths,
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
    pub grants: GuestGrants,
}

pub enum GuestGrants {
    All,
    Table(GrantsSpec),
}

impl Parse for GuestGrants {
    fn parse(input: ParseStream) -> Result<Self> {
        if input.peek(syn::token::Brace) {
            return input.parse().map(Self::Table);
        }
        let key: Ident = input.parse()?;
        if key == "all" {
            Ok(Self::All)
        } else {
            Err(syn::Error::new(key.span(), "expected `grants: { … }` or `grants: all`"))
        }
    }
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

        let grants = grants.ok_or_else(|| {
            syn::Error::new(
                span,
                "guest entry is missing grants: add `grants: { … }` or `grants: all`",
            )
        })?;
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
    pub mounts: Vec<GrantMount>,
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

pub struct GrantMount {
    pub name: Expr,
    // absent, the entry is read-only
    pub writable: Option<Expr>,
}

impl GrantMount {
    // A Rust block can name a mount too, including `{ module::name() }`.
    fn is_table(input: ParseStream) -> Result<bool> {
        if !input.peek(syn::token::Brace) {
            return Ok(false);
        }
        let content;
        syn::braced!(content in input.fork());
        Ok(content.peek(Ident) && content.peek2(Token![:]) && !content.peek2(Token![::]))
    }
}

impl Parse for GrantMount {
    fn parse(input: ParseStream) -> Result<Self> {
        if !Self::is_table(input)? {
            return Ok(Self {
                name: input.parse()?,
                writable: None,
            });
        }
        let mut name = None;
        let mut writable = None;
        let span = parse_kv_block(input, |key, value| {
            match key.to_string().as_str() {
                "name" => name = Some(value.parse()?),
                "writable" => writable = Some(value.parse()?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown grants mount key `{other}`; expected `name` or `writable`"
                        ),
                    ));
                }
            }
            Ok(())
        })?;
        name.map(|name| Self { name, writable })
            .ok_or_else(|| syn::Error::new(span, "grants mount entry is missing `name`"))
    }
}
