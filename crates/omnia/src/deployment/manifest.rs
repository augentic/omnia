//! The deployment manifest (`omnia.toml`) and its parts.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use omnia_core::{
    Digest, Grants, GuestId, HttpRoutes, PatternRoutes, ResolvedPreopen, Routes, Source, SourceSpec,
};
use serde::de::value::MapAccessDeserializer;
use serde::{Deserialize, de};

// the optional capabilities this build compiled in; a manifest may only
// declare what the build serves
#[derive(Clone, Copy, Debug)]
pub(super) struct Features {
    // the `[plugins]` table and package sources
    pub(super) loader: bool,
}

impl Features {
    pub(super) const COMPILED: Self = Self {
        loader: cfg!(feature = "loader"),
    };
}

/// The deployment manifest: every guest that may run, what they mount, and
/// where packages are kept and fetched from.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Manifest {
    /// Registry population: each entry maps an identity to a source.
    #[serde(rename = "guest")]
    pub guests: Vec<GuestEntry>,
    /// Working-tree mounts, each preopened into the sandbox of every guest
    /// whose grants reach it.
    #[serde(rename = "mount")]
    pub mounts: Vec<Mount>,
    /// What of the host's environment guests see.
    pub env: Env,
    /// The package store and the registry routing every package — a
    /// declared `source.package` or one a guest loads — is acquired through;
    /// absent, every package is refused.
    pub plugins: Option<PluginsConfig>,
    /// Transport configuration for host-mediated calls.
    pub transport: Transport,
}

impl Manifest {
    /// Start an empty programmatic manifest.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a manifest and resolve its relative paths against its directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the current directory cannot be read, or the file
    /// cannot be read or parsed as TOML.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading manifest {}", path.display()))?;
        let mut manifest: Self = toml::from_str(&text)
            .with_context(|| format!("parsing manifest {}", path.display()))?;
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        manifest.resolve_names();
        manifest.resolve_paths(base);
        Ok(manifest)
    }

    /// Create a single-guest manifest from a component file.
    ///
    /// The guest takes the file's stem as its name, loads at boot, and
    /// reaches everything the deployment grants.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read.
    pub fn from_wasm(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bytes =
            fs::read(path).with_context(|| format!("reading component {}", path.display()))?;
        let name = GuestId::from_path(&path.to_string_lossy());
        Ok(Self::new().guest(GuestEntry::new(name.as_str(), bytes).grants(Grants::all())))
    }

    /// Append a guest.
    #[must_use]
    pub fn guest(mut self, guest: GuestEntry) -> Self {
        self.guests.push(guest);
        self
    }

    /// Append workspace mounts.
    #[must_use]
    pub fn mounts(mut self, mounts: impl IntoIterator<Item = Mount>) -> Self {
        self.mounts.extend(mounts);
        self
    }

    /// Pass the host variables `names` to every guest whose grants reach
    /// them (the manifest's `[env] inherit`).
    ///
    /// Each name is whole, or a prefix that ends in `*`. `*` alone passes
    /// every variable.
    #[must_use]
    pub fn inherit<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.env.inherit.extend(names.into_iter().map(Into::into));
        self
    }

    /// Set where the wasm-pkg client configuration comes from (the manifest's
    /// `[plugins] registries`): the routing of every package.
    #[must_use]
    pub fn registries(mut self, config: impl Into<RegistryConfig>) -> Self {
        self.plugins.get_or_insert_default().registries = Some(config.into());
        self
    }

    /// Set the package store (the manifest's `[plugins] store`): the
    /// directory every acquired package is read from first and written to
    /// once.
    #[must_use]
    pub fn store(mut self, root: impl Into<PathBuf>) -> Self {
        self.plugins.get_or_insert_default().store = Some(root.into());
        self
    }

    /// Set the read-only mounts the guest loader may load components from by path.
    ///
    /// Names are exact. An empty list allows no path loads.
    #[must_use]
    pub fn plugin_paths<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.plugins.get_or_insert_default().paths = names.into_iter().map(Into::into).collect();
        self
    }

    /// Set the grants a guest loaded at run time by path or package runs
    /// under, within its loader's (the manifest's `[plugins.grants]`).
    #[must_use]
    pub fn plugin_grants(mut self, grants: Grants) -> Self {
        self.plugins.get_or_insert_default().grants = grants;
        self
    }

    pub(super) fn validate(&self, features: Features) -> Result<Vec<Source>> {
        let mut names = BTreeSet::new();
        for entry in &self.guests {
            if entry.name.is_empty() {
                bail!(
                    "a [[guest]] entry names no guest ({:?}): set `name`, or give a `source.path` \
                     whose file stem names it, or a `source.package` whose reference names it",
                    entry.source
                );
            }
            if !names.insert(entry.name.as_str()) {
                bail!("duplicate [[guest]] name `{}`: guest names must be unique", entry.name);
            }
        }
        if self.guests.is_empty() {
            bail!("manifest defines no [[guest]] entry");
        }
        let marked: Vec<&str> =
            self.guests.iter().filter(|e| e.command).map(|e| e.name.as_str()).collect();
        if marked.len() > 1 {
            bail!(
                "multiple [[guest]] entries marked `command = true` ({}): at most one guest may \
                 be the command guest",
                marked.join(", ")
            );
        }
        for entry in &self.env.inherit {
            omnia_core::env::pattern(entry)
                .map_err(|error| anyhow!("`[env] inherit` entry {error}"))?;
        }
        let mounts: Vec<&str> = self.mounts.iter().map(|mount| mount.name.as_str()).collect();
        let mut sources = Vec::with_capacity(self.guests.len());
        for entry in &self.guests {
            let grants = entry.grants.as_ref().with_context(|| {
                format!(
                    "guest `{}` is missing grants: add `[guest.grants]` or set \
                     `grants = \"all\"` (in Rust, call `GuestEntry::grants`)",
                    entry.name
                )
            })?;
            grants
                .validate(&mounts, &self.env.inherit)
                .with_context(|| format!("guest `{}` has invalid grants", entry.name))?;
            sources.push(entry.to_source(grants.clone()));
        }
        if let Some(plugins) = &self.plugins {
            plugins
                .grants
                .validate(&mounts, &self.env.inherit)
                .context("`[plugins.grants]` is invalid")?;
        }
        if self.transport.default != TransportKind::InProcess {
            bail!(
                "transport `{:?}` is not yet implemented; only in-process transport is supported",
                self.transport.default
            );
        }
        // refuse policy the compiled runtime cannot serve, rather than never install it
        if !features.loader {
            if self.plugins.is_some() {
                bail!(
                    "this runtime was built without the `loader` feature; remove `plugins` or \
                     enable the feature on the `omnia` dependency (`features = [\"loader\"]`)"
                );
            }
            if let Some((entry, package)) =
                self.guests.iter().find_map(|entry| match &entry.source {
                    SourceSpec::Package(package) => Some((entry, package)),
                    SourceSpec::Path(_) | SourceSpec::Bytes(_) => None,
                })
            {
                bail!(
                    "guest `{}` is the package `{package}`, but this runtime was built without \
                     the `loader` feature; give it a `source.path` or enable the feature on the \
                     `omnia` dependency (`features = [\"loader\"]`)",
                    entry.name
                );
            }
        }
        Ok(sources)
    }

    // A `[[guest]]` that names no guest is named by its file's stem or its
    // package reference without the version.
    fn resolve_names(&mut self) {
        for guest in &mut self.guests {
            if !guest.name.is_empty() {
                continue;
            }
            match &guest.source {
                SourceSpec::Path(path) => {
                    guest.name = GuestId::from_path(&path.to_string_lossy()).as_str().into();
                }
                SourceSpec::Package(reference) => {
                    guest.name = GuestId::from_package(reference).as_str().into();
                }
                SourceSpec::Bytes(_) => {}
            }
        }
    }

    fn resolve_paths(&mut self, base: &Path) {
        for guest in &mut self.guests {
            if let SourceSpec::Path(path) = &mut guest.source
                && path.is_relative()
            {
                *path = base.join(&*path);
            }
        }
        for mount in &mut self.mounts {
            if mount.path.is_relative() && !is_home_relative(&mount.path) {
                mount.path = base.join(&mount.path);
            }
        }
        if let Some(plugins) = &mut self.plugins {
            if let Some(RegistryConfig::Path(path)) = &mut plugins.registries
                && path.is_relative()
            {
                *path = base.join(&*path);
            }
            if let Some(store) = &mut plugins.store
                && store.is_relative()
                && !is_home_relative(store)
            {
                *store = base.join(&*store);
            }
        }
    }

    // `~/` alone, never `~user/`, so a deployment names the operator's home
    // without knowing it
    pub(super) fn expand_home(&mut self) -> Result<()> {
        let mut home = None;
        let mut expand = |path: &mut PathBuf| -> Result<()> {
            let Ok(rest) = path.strip_prefix("~") else {
                return Ok(());
            };
            let home =
                match &home {
                    Some(home) => home,
                    None => home.insert(std::env::var_os("HOME").map(PathBuf::from).with_context(
                        || format!("expanding `{}`: HOME is unset", path.display()),
                    )?),
                };
            *path = home.join(rest);
            Ok(())
        };
        for mount in &mut self.mounts {
            expand(&mut mount.path)?;
        }
        if let Some(store) = self.plugins.as_mut().and_then(|plugins| plugins.store.as_mut()) {
            expand(store)?;
        }
        Ok(())
    }

    // the wasm-pkg client configuration as TOML text, a `Path` read now
    #[cfg(feature = "loader")]
    pub(super) fn registry_config(&self) -> Result<Option<String>> {
        self.plugins
            .as_ref()
            .and_then(|plugins| plugins.registries.as_ref())
            .map(|config| match config {
                RegistryConfig::Path(path) => fs::read_to_string(path).with_context(|| {
                    format!("reading the `registries` configuration {}", path.display())
                }),
                RegistryConfig::Contents(contents) => Ok(contents.to_string()),
            })
            .transpose()
    }

    #[cfg(feature = "loader")]
    #[must_use]
    pub(super) fn store_root(&self) -> Option<&Path> {
        self.plugins.as_ref().and_then(|plugins| plugins.store.as_deref())
    }

    #[must_use]
    pub(super) fn routes(&self) -> Routes {
        let pairs = |select: fn(&GuestRoutes) -> &Vec<String>| {
            self.guests.iter().flat_map(move |guest| {
                select(&guest.routes)
                    .iter()
                    .map(|pattern| (pattern.clone(), GuestId::from(guest.name.as_str())))
            })
        };
        let http = HttpRoutes::new(pairs(|routes| &routes.http));
        let messaging = PatternRoutes::new(pairs(|routes| &routes.messaging));
        let websocket = PatternRoutes::new(pairs(|routes| &routes.websocket));
        Routes::new(http, messaging, websocket)
    }

    #[must_use]
    pub(super) fn command_guest(&self) -> Option<GuestId> {
        self.guests.iter().find(|e| e.command).map(|e| GuestId::from(e.name.as_str()))
    }

    #[must_use]
    pub(super) fn preopens(&self) -> Vec<ResolvedPreopen> {
        self.mounts
            .iter()
            .map(|mount| ResolvedPreopen {
                name: mount.name.clone(),
                host_path: Path::new(".").join(&mount.path),
                writable: mount.writable,
            })
            .collect()
    }
}

// a path the deployment names relative to the operator's home, expanded at
// assembly rather than against the manifest's directory
fn is_home_relative(path: &Path) -> bool {
    path.starts_with("~")
}

/// The `[env]` table: what of the host's environment guests see.
///
/// A guest's environment holds the host variables `inherit` names that its
/// grants reach, read once at startup. The runtime also sets `RUST_LOG` to
/// the run's tracing directives, and `NO_COLOR` when the console does not
/// colour its lines.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Env {
    /// The host variables guests see, each a whole name or a prefix that
    /// ends in `*`. `*` alone passes every variable.
    pub inherit: Vec<String>,
}

/// The `[plugins]` table: where acquired packages are kept, how they are
/// routed to a registry, and what a guest loaded at run time reaches.
///
/// Every package — a declared `source.package` at its first use, a package a
/// guest loads — is read from the `store` first and, when it is not there,
/// fetched from the registry `registries` routes it to and written to the
/// store once. A deployment naming neither refuses every package.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PluginsConfig {
    /// The package store: one directory, each release filed as
    /// `namespace_name@version.wasm`. A leading `~/` is the operator's home;
    /// [`Manifest::load`] resolves another relative path against the
    /// manifest's directory. It need not exist until a package is written,
    /// and may not lie beneath a writable mount. Absent, a fetched package is
    /// kept nowhere.
    pub store: Option<PathBuf>,
    /// Where the wasm-pkg client configuration that routes packages comes
    /// from; absent, a package the store does not hold is refused.
    pub registries: Option<RegistryConfig>,
    /// Exact names of read-only mounts the guest loader may load components from by path.
    ///
    /// Absent or empty, no mount can supply components for a path load.
    pub paths: Vec<String>,
    /// The grants a guest loaded at run time by path or package runs under,
    /// within the grants of the guest that loaded it.
    ///
    /// Absent, such a guest runs under its loader's grants. A declared guest
    /// a load names keeps its own.
    #[serde(default = "Grants::all")]
    pub grants: Grants,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            store: None,
            registries: None,
            paths: Vec::new(),
            grants: Grants::all(),
        }
    }
}

/// Where the wasm-pkg client configuration comes from: the `[plugins]`
/// table of a manifest names a `registries.path`; the `runtime!` macro and
/// the programmatic API carry the `contents`.
///
/// The configuration is the schema of `wkg`'s own `config.toml`: a
/// `default_registry`, `namespace_registries` and `package_registry_overrides`
/// routing past it, and per-registry backend settings. It alone routes a
/// package to a registry; one it routes nowhere, and the store lacks, is
/// refused.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RegistryConfig {
    /// A TOML file. [`Manifest::load`] resolves a relative path against the
    /// manifest's directory; a relative path set programmatically resolves
    /// against the process working directory.
    Path(PathBuf),
    /// The TOML text itself (typically an `include_str!`). TOML cannot
    /// express this variant; it is set through the `runtime!` macro or the
    /// programmatic API.
    #[serde(skip)]
    Contents(Cow<'static, str>),
}

impl RegistryConfig {
    /// The configuration as TOML text.
    pub fn contents(value: impl Into<Cow<'static, str>>) -> Self {
        Self::Contents(value.into())
    }
}

impl From<&'static str> for RegistryConfig {
    fn from(contents: &'static str) -> Self {
        Self::Contents(Cow::Borrowed(contents))
    }
}

impl From<String> for RegistryConfig {
    fn from(contents: String) -> Self {
        Self::Contents(Cow::Owned(contents))
    }
}

impl From<PathBuf> for RegistryConfig {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

impl From<&Path> for RegistryConfig {
    fn from(path: &Path) -> Self {
        Self::Path(path.to_path_buf())
    }
}

/// A single workspace mount: a host directory preopened into the guest
/// sandbox under a guest-visible name.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    /// Guest-visible name `preopens.get-directories()` returns (e.g. `.`).
    pub name: String,
    /// Host path. [`Manifest::load`] resolves relative paths against the
    /// manifest's directory; a relative path set programmatically resolves
    /// against the process working directory.
    pub path: PathBuf,
    /// Read+write when `true`; read-only (the review-flow default) otherwise.
    #[serde(default)]
    pub writable: bool,
}

/// A single registry population entry.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestEntry {
    /// The guest's name: the [`GuestId`] it registers under, dispatches by,
    /// and is loaded as. Absent in a manifest file, the source path's file
    /// stem (`./guests/echo.wasm` is `echo`) or the package reference without
    /// its version (`acme:tool@1.2.3` is `acme:tool`) names the guest.
    #[serde(default)]
    pub name: String,
    /// Where the guest's component bytes come from, which decides when it
    /// loads: embedded bytes at boot, a path or package at first use.
    pub source: SourceSpec,
    /// Inbound routes targeting this guest, one list per trigger.
    #[serde(default)]
    pub routes: GuestRoutes,
    /// Marks this guest as the command-mode `wasi:cli/run` target; without a
    /// marked guest the sole exporter among the guests loaded at boot is the
    /// catch-all.
    #[serde(default)]
    pub command: bool,
    /// The `sha256:<hex>` the source's bytes must hash to, checked when they
    /// become a guest. A path read at first use admits `omnia compile`
    /// output only when pinned.
    #[serde(default)]
    pub digest: Option<Digest>,
    /// What of the deployment the guest reaches.
    ///
    /// A manifest uses `[guest.grants]` or `grants = "all"`. A deployment
    /// cannot be built while this field is [`None`].
    #[serde(default, deserialize_with = "guest_grants")]
    pub grants: Option<Grants>,
}

fn guest_grants<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Grants>, D::Error> {
    struct GuestGrants;

    impl<'de> de::Visitor<'de> for GuestGrants {
        type Value = Grants;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a grants table or the string \"all\"")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Grants, E> {
            if value == "all" {
                Ok(Grants::all())
            } else {
                Err(E::invalid_value(de::Unexpected::Str(value), &self))
            }
        }

        fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> std::result::Result<Grants, M::Error> {
            Grants::deserialize(MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_any(GuestGrants).map(Some)
}

impl GuestEntry {
    /// Create a named guest from a local component path, embedded component
    /// bytes, or a package reference.
    ///
    /// Set its policy with [`Self::grants`] before building the deployment.
    #[must_use]
    pub fn new(name: impl Into<String>, source: impl Into<SourceSpec>) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
            routes: GuestRoutes::default(),
            command: false,
            digest: None,
            grants: None,
        }
    }

    /// Create a guest from component bytes embedded in the host binary, named
    /// by the stem of the file they were read from.
    ///
    /// Set its policy with [`Self::grants`] before building the deployment.
    #[must_use]
    pub fn embedded(path: &str, bytes: &'static [u8]) -> Self {
        Self::new(GuestId::from_path(path).as_str(), bytes)
    }

    /// Create a guest from a package reference, named by the reference
    /// without its version (`acme:tool@1.2.3` is `acme:tool`).
    ///
    /// Set its policy with [`Self::grants`] before building the deployment.
    #[must_use]
    pub fn package(reference: &str) -> Self {
        Self::new(GuestId::from_package(reference).as_str(), SourceSpec::package(reference))
    }

    /// Append an HTTP prefix route targeting this guest.
    #[must_use]
    pub fn route_http(mut self, prefix: impl Into<String>) -> Self {
        self.routes.http.push(prefix.into());
        self
    }

    /// Append a messaging topic route targeting this guest.
    #[must_use]
    pub fn route_messaging(mut self, topic: impl Into<String>) -> Self {
        self.routes.messaging.push(topic.into());
        self
    }

    /// Append a WebSocket route targeting this guest.
    #[must_use]
    pub fn route_websocket(mut self, route: impl Into<String>) -> Self {
        self.routes.websocket.push(route.into());
        self
    }

    /// Mark this guest as the command-mode `wasi:cli/run` target.
    #[must_use]
    pub const fn command(mut self) -> Self {
        self.command = true;
        self
    }

    /// Require the source's bytes to hash to `digest`.
    #[must_use]
    pub const fn digest(mut self, digest: Digest) -> Self {
        self.digest = Some(digest);
        self
    }

    /// Set the policy the guest runs under.
    #[must_use]
    pub fn grants(mut self, grants: Grants) -> Self {
        self.grants = Some(grants);
        self
    }

    fn to_source(&self, grants: Grants) -> Source {
        let source = Source::new(self.name.as_str(), self.source.clone()).granted(grants);
        match self.digest {
            Some(digest) => source.pinned(digest),
            None => source,
        }
    }
}

/// A guest's inbound routes, one pattern list per trigger; the containing
/// guest is the implicit target.
///
/// `deny_unknown_fields` turns a misspelled trigger (`routes.grpc = [...]`)
/// into a loud parse error rather than a silent no-op.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuestRoutes {
    /// HTTP path prefixes, matched by longest prefix.
    pub http: Vec<String>,
    /// Messaging topic patterns (`.`-tokenised, `*` one token, `>` trailing
    /// tokens).
    pub messaging: Vec<String>,
    /// WebSocket route patterns (same syntax as messaging).
    pub websocket: Vec<String>,
}

/// Transport configuration for host-mediated calls.
///
/// Only the in-process default is implemented; manifest validation rejects any
/// other value.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transport {
    /// The transport used for host-mediated calls.
    pub default: TransportKind,
}

/// A transport mechanism for host-mediated calls.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    /// In-process in-memory routing — the co-located default (the only implemented kind).
    #[default]
    InProcess,
    /// Unix-domain socket (same node, separate processes).
    Unix,
    /// NATS (cross-node).
    Nats,
    /// QUIC (cross-node).
    Quic,
}

// Unit tests by design: manifest parsing/validation is pure translation.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugins_without_loader() {
        let manifest = Manifest::new()
            .guest(GuestEntry::new("a", "./a.wasm").grants(Grants::all()))
            .registries("default_registry = \"ghcr.io\"\n");
        let error = manifest
            .validate(Features { loader: false })
            .expect_err("a plugins table needs the loader feature");
        assert!(error.to_string().contains("without the `loader` feature"), "{error}");

        let manifest = Manifest::new()
            .guest(GuestEntry::new("a", "./a.wasm").grants(Grants::all()))
            .store("store");
        manifest.validate(Features { loader: false }).expect_err("a store needs it too");
    }

    // A package source is fetched through the guest loader's registry
    // client, which only the `loader` feature builds.
    #[test]
    fn package_without_loader() {
        let manifest = Manifest::new()
            .guest(GuestEntry::new("app", "./app.wasm").grants(Grants::all()))
            .guest(GuestEntry::package("acme:tool@1.0.0").grants(Grants::all()));
        manifest.validate(Features { loader: true }).expect("a package validates");
        let error = manifest
            .validate(Features { loader: false })
            .expect_err("a package needs the loader feature");
        assert!(error.to_string().contains("without the `loader` feature"), "{error}");
        assert!(error.to_string().contains("acme:tool"), "{error}");
    }

    #[test]
    fn env_table() {
        let manifest: Manifest = toml::from_str(
            "[env]\ninherit = [\"ORDERS_*\", \"HOME\", \"*\"]\n\n[[guest]]\nname = \
             \"app\"\nsource.path = \"app.wasm\"\ngrants = \"all\"\n",
        )
        .expect("the table parses");
        assert_eq!(manifest.env.inherit, ["ORDERS_*", "HOME", "*"]);
        manifest.validate(Features { loader: false }).expect("every entry is a pattern");

        let unknown = toml::from_str::<Manifest>("[env]\npass = [\"HOME\"]\n");
        assert!(unknown.is_err(), "an unknown key is refused");

        let error = Manifest::new()
            .guest(GuestEntry::new("app", "./app.wasm"))
            .inherit(["ORDERS-URL"])
            .validate(Features { loader: false })
            .expect_err("not a variable pattern");
        assert!(error.to_string().contains("`[env] inherit` entry `ORDERS-URL`"), "{error}");
    }

    #[test]
    fn mount_table() {
        let error = toml::from_str::<Manifest>(
            "[[mount]]\nname = \"data\"\npath = \"data\"\nwriteable = true\n",
        )
        .expect_err("an unknown key is refused");
        assert!(error.to_string().contains("unknown field `writeable`"), "{error}");
    }

    #[test]
    fn grants_tables() {
        let manifest: Manifest = toml::from_str(
            r#"
            [env]
            inherit = ["ORDERS_*"]

            [[mount]]
            name = "data"
            path = "data"

            [plugins.grants]
            mounts = ["data"]
            interfaces = ["wasi:*"]

            [[guest]]
            name = "app"
            source.path = "app.wasm"

            [guest.grants]
            env = ["ORDERS_*"]
            mounts = ["data"]
            hosts = ["api.example.com", "*.cdn.example.com"]
            guests = ["pricing", "acme:*"]
            interfaces = ["wasi:*", "omnia:otel"]

            [[guest]]
            name = "closed"
            source.path = "closed.wasm"

            [guest.grants]

            [[guest]]
            name = "open"
            source.path = "open.wasm"
            grants = "all"
            "#,
        )
        .expect("the tables parse");
        assert_eq!(
            manifest.guests[0].grants,
            Some(
                Grants::none()
                    .env(["ORDERS_*"])
                    .mounts(["data"])
                    .hosts(["api.example.com", "*.cdn.example.com"])
                    .guests(["pricing", "acme:*"])
                    .interfaces(["wasi:*", "omnia:otel"])
            )
        );
        assert_eq!(manifest.guests[1].grants, Some(Grants::none()));
        assert_eq!(manifest.guests[2].grants, Some(Grants::all()));
        assert_eq!(
            manifest.plugins.as_ref().map(|plugins| &plugins.grants),
            Some(&Grants::none().mounts(["data"]).interfaces(["wasi:*"]))
        );
        manifest.validate(Features { loader: true }).expect("the grants are valid");

        let error = toml::from_str::<Manifest>(
            "[[guest]]\nname = \"app\"\nsource.path = \"app.wasm\"\n\n[guest.grants]\nnetwork = \
             [\"api.example.com\"]\n",
        )
        .expect_err("an unknown key is refused");
        assert!(error.to_string().contains("unknown field `network`"), "{error}");
    }

    #[test]
    fn grants_mount_entries() {
        let manifest: Manifest = toml::from_str(
            r#"
            [[mount]]
            name = "src"
            path = "src"
            writable = true

            [[mount]]
            name = "out"
            path = "out"

            [plugins.grants]
            mounts = ["src", { name = "out", writable = true }]

            [[guest]]
            name = "plain"
            source.path = "app.wasm"
            [guest.grants]
            mounts = ["src"]

            [[guest]]
            name = "table"
            source.path = "app.wasm"
            [guest.grants]
            mounts = [{ name = "src" }]

            [[guest]]
            name = "explicit"
            source.path = "app.wasm"
            [guest.grants]
            mounts = [{ name = "src", writable = false }]
            "#,
        )
        .expect("the tables parse");
        for guest in &manifest.guests {
            assert_eq!(guest.grants, Some(Grants::none().mounts(["src"])), "{}", guest.name);
        }
        assert_eq!(
            manifest.plugins.as_ref().map(|plugins| &plugins.grants),
            Some(&Grants::none().mounts(["src"]).writable_mounts(["out"]))
        );
        manifest.validate(Features { loader: true }).expect("the grants are valid");

        let refusals = [
            ("{ writable = false }", "missing field `name`"),
            ("{ name = \".\", path = \".\" }", "unknown field `path`"),
        ];
        for (entry, needle) in refusals {
            let error = toml::from_str::<Manifest>(&format!(
                "[[guest]]\nname = \"app\"\nsource.path = \"app.wasm\"\n\n[guest.grants]\nmounts = \
                 [{entry}]\n"
            ))
            .expect_err("the entry is refused");
            assert!(error.to_string().contains(needle), "{entry}: {error}");
        }
    }

    #[test]
    fn invalid_grants() {
        let refusals = [
            (Grants::none().env(["PATH"]), "`env` entry `PATH` reaches no variable"),
            (Grants::none().mounts(["data"]), "`mounts` entry `data` names no mount"),
            (Grants::none().hosts(["2130706433"]), "`hosts` entry `2130706433` ends in a numeric"),
            (Grants::none().guests(["a*b"]), "`guests` entry `a*b` is not a guest name"),
            (
                Grants::none().interfaces(["wasi:http/types"]),
                "`interfaces` entry `wasi:http/types`",
            ),
        ];
        for (grants, needle) in refusals {
            let error = Manifest::new()
                .guest(GuestEntry::new("app", "./app.wasm").grants(grants))
                .inherit(["ORDERS_*"])
                .validate(Features { loader: false })
                .expect_err("the guest's grants are invalid");
            assert!(format!("{error:#}").contains("guest `app` has invalid grants"), "{error:#}");
            assert!(format!("{error:#}").contains(needle), "{error:#}");
        }

        let error = Manifest::new()
            .guest(GuestEntry::new("app", "./app.wasm").grants(Grants::all()))
            .plugin_grants(Grants::none().mounts(["data"]))
            .validate(Features { loader: true })
            .expect_err("the loaded guests' grants are invalid");
        assert!(format!("{error:#}").contains("`[plugins.grants]` is invalid"), "{error:#}");
        assert!(format!("{error:#}").contains("`mounts` entry `data` names no mount"), "{error:#}");
    }
}
