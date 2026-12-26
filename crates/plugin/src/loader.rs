//! The `omnia:plugins/loader` load path.

use std::future::Future;
use std::io;
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use cap_std::fs::Dir;
use omnia_core::{
    Backends, Digest, Error, ErrorKind, Grants, Guest, GuestId, Mount, MountRegistry, Reach,
    Runtime, plain_subpath,
};
use wasm_pkg_client::Registry;

use crate::admission::Admission;
use crate::registry;
use crate::source::Location;

/// Host-side `omnia:plugins/loader.load` — embedder sugar over the runtime's
/// installed [`Plugins`] extension.
pub trait PluginLoader {
    /// Ensure the guest `from` names is active and return its handle, as
    /// [`Plugins::load`] does for a caller holding [`Grants::all`].
    ///
    /// # Errors
    ///
    /// - [`Unsupported`](ErrorKind::Unsupported) on a runtime with no
    ///   [`Plugins`] installed.
    /// - Any other kind [`Plugins::load`] reports.
    fn load(
        &self, from: Location, pin: Option<Digest>,
    ) -> impl Future<Output = Result<Result<Plugin, LoadConflict>, Error>> + Send;
}

impl<B: Backends> PluginLoader for Runtime<B> {
    fn load(
        &self, from: Location, pin: Option<Digest>,
    ) -> impl Future<Output = Result<Result<Plugin, LoadConflict>, Error>> + Send {
        let plugins = self.extensions().get::<Plugins>();
        async move {
            match plugins {
                Some(plugins) => plugins.load(from, pin, &Grants::all(), &self.reach()).await,
                None => Err(no_plugins(&from)),
            }
        }
    }
}

// A runtime that linked the loader host but installed no `Plugins`
// extension, which `Deployment::assemble` always installs.
pub fn no_plugins(from: &Location) -> Error {
    Error::unsupported(format!(
        "this runtime has no guest loader installed; loading `{from}` needs a runtime assembled \
         by `Deployment::assemble`"
    ))
}

/// The guest loader a runtime holds, over the deployment's grant.
///
/// The grant is the deployment's declared guests, the read-only mounts it
/// names in `plugins.paths`, and the registry source its packages come through.
/// It is fixed at install, and [`load`](Self::load) resolves every location inside it.
pub struct Plugins {
    mounts: Vec<String>,
    paths: Vec<Arc<Mount>>,
    grants: Grants,
    admission: Box<dyn Admission>,
}

impl Plugins {
    /// Install the loader with the deployment's `plugins.paths` and `[plugins.grants]`.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// - `grants` fail [`Runtime::validate_grants`];
    /// - a `paths` entry names no mount or names a writable mount;
    /// - a writable mount and a mount named in `paths` share or nest their directories;
    /// - the capability is already installed.
    #[doc(hidden)]
    pub fn install<B: Backends>(
        runtime: &Runtime<B>, grants: Grants, paths: &[String],
    ) -> anyhow::Result<()> {
        runtime.validate_grants(&grants).context("the guest loader's grants are invalid")?;
        let mounts = runtime.mounts();
        let paths = paths
            .iter()
            .map(|name| {
                let mount =
                    mounts.entries().iter().find(|mount| mount.name == *name).with_context(
                        || format!("`plugins.paths` entry `{name}` names no mount"),
                    )?;
                ensure!(!mount.writable(), "`plugins.paths` entry `{name}` names a writable mount");
                Ok(Arc::clone(mount))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        check_mounts(mounts, &paths)?;
        let plugins = Self {
            mounts: mounts.entries().iter().map(|mount| mount.name.clone()).collect(),
            paths,
            grants,
            admission: Box::new(runtime.downgrade()),
        };
        ensure!(
            runtime.extensions().insert(plugins),
            "the plugins capability installs exactly once per runtime"
        );
        Ok(())
    }

    /// Ensure the guest `from` names is active and return its handle, loading
    /// it under `caller` with the calling invocation's resolved `mounts`.
    ///
    /// The name the location derives must be one of `caller`'s
    /// [`guests`](Grants::guests), whatever the location.
    ///
    /// - A declared name goes through the runtime's first-use seam. The
    ///   deployment's entry is its source, its pin, and its grants. A guest
    ///   already loaded is attested.
    /// - A path or package is acquired inside the deployment's grant. A path
    ///   is read beneath a read-only mount `caller` reaches and the deployment
    ///   names in `plugins.paths`. A package comes
    ///   from the registry the deployment routes it to. A package it routes
    ///   nowhere comes from the registry the load names, only when
    ///   `caller`'s [`hosts`](Grants::hosts) reach that registry's host and
    ///   every host its fetch leads to.
    /// - The bytes are admitted as caller-named: held to `pin` when one is
    ///   given, raw wasm alone, under the name the location derives, which no
    ///   entry of the deployment may declare. The guest runs under the
    ///   deployment's `[plugins.grants]`, else [`Grants::all`], within
    ///   `caller`. A name already active under the same bytes and grants is
    ///   attested.
    ///
    /// Idempotent on (name, digest). A path or package whose bytes miss
    /// `pin`, or whose name is active under other bytes, loads nothing and
    /// answers a [`LoadConflict`].
    ///
    /// # Errors
    ///
    /// - [`NotFound`](ErrorKind::NotFound) for a location that names
    ///   nothing, a path beneath no mount included.
    /// - [`Denied`](ErrorKind::Denied) for:
    ///   - a location deriving a name outside `caller`'s
    ///     [`guests`](Grants::guests);
    ///   - a path or package deriving a name the deployment declares, or one
    ///     active under other grants;
    ///   - a path beneath a mount `caller` does not reach, a writable mount,
    ///     or a mount not named in `plugins.paths`;
    ///   - a path the filesystem refuses to read;
    ///   - a registry named for a package the deployment routes elsewhere;
    ///   - a registry named whose host, or a host its fetch leads to, `caller`
    ///     does not reach;
    ///   - a component importing code from a package its grants do not
    ///     reach.
    /// - [`Invalid`](ErrorKind::Invalid) for a declared name with a pin, a
    ///   malformed path, package or registry, or pre-compiled bytes where raw
    ///   wasm alone is admitted.
    /// - [`Unsupported`](ErrorKind::Unsupported) for a package the runtime
    ///   cannot fetch.
    /// - [`Unavailable`](ErrorKind::Unavailable) when a read or fetch fails.
    /// - [`Other`](ErrorKind::Other) when the registration fails or the
    ///   runtime has shut down.
    pub async fn load(
        &self, from: Location, pin: Option<Digest>, caller: &Grants, mounts: &Reach,
    ) -> Result<Result<Plugin, LoadConflict>, Error> {
        // hold the name the location derives to the caller's guests
        let id = from.id();
        if !caller.allows_guest(id.as_str()) {
            return Err(Error::denied(format!(
                "the loading guest's grants reach no guest `{id}`, which `{from}` names"
            )));
        }

        // acquire the bytes the location names, inside the grant; a name the
        // runtime refuses caller-named bytes under is refused before any read
        let bytes = match &from {
            Location::Declared(name) => {
                if pin.is_some() {
                    return Err(Error::invalid(format!(
                        "`{name}` is declared by the deployment, which pins it; the load takes \
                         no digest"
                    )));
                }
                let plugin = self.admission.guest(&id).await?;
                tracing::info!(%id, digest = %plugin.digest, "declared guest loaded");
                return Ok(Ok(plugin));
            }
            Location::Path(path) => {
                self.admission.admits(&id)?;
                self.read(path, mounts).await?
            }
            Location::Registry { package, endpoint } => {
                self.admission.admits(&id)?;
                if let Some(endpoint) = endpoint {
                    check_registry(endpoint, caller)?;
                }
                self.admission.acquire(package, endpoint.as_deref(), caller).await?
            }
        };

        // admit under the deployment's grants within the caller's, which a refusal names
        let grants = self.grants.within(caller);
        let admitted = self.admission.admit_bytes(id.clone(), bytes, pin, grants).await;
        let loaded = admitted.map_err(|error| match error.kind() {
            ErrorKind::Denied => Error::denied(format!(
                "{error}; a guest loaded by path or package runs under the deployment's \
                 `[plugins.grants]` within the loading guest's grants"
            )),
            _ => error,
        })?;
        match &loaded {
            Ok(plugin) => tracing::info!(%id, digest = %plugin.digest, "guest loaded"),
            Err(conflict) => tracing::debug!(%id, found = %conflict.found, "guest load conflicted"),
        }
        Ok(loaded)
    }

    async fn read(&self, path: &str, mounts: &Reach) -> Result<Vec<u8>, Error> {
        let (dir, subpath) = self.resolve(path, mounts)?;
        let read = tokio::task::spawn_blocking(move || {
            dir.read(&subpath).map_err(|error| {
                let detail = format!("reading component `{subpath}`: {error}");
                match error.kind() {
                    io::ErrorKind::NotFound => Error::not_found(detail),
                    io::ErrorKind::PermissionDenied => Error::denied(detail),
                    _ => Error::unavailable(detail),
                }
            })
        });
        read.await.unwrap_or_else(|error| {
            Err(Error::other(format!("the component read task failed: {error}")))
        })
    }

    // Resolve over the caller's reach before authorizing the selected mount,
    // so an unnamed mount never falls through to a named parent.
    fn resolve(&self, path: &str, mounts: &Reach) -> Result<(Arc<Dir>, String), Error> {
        let Some((root, subpath)) = beneath(mounts.entries(), path, |mount| &mount.name) else {
            return Err(match beneath(&self.mounts, path, String::as_str) {
                Some((root, _)) => Error::denied(format!(
                    "path `{path}` is beneath the mount `{root}`, which the loading guest's grants \
                     do not reach"
                )),
                None => Error::not_found(format!(
                    "path `{path}` is beneath no mount of this deployment"
                )),
            });
        };
        if root.is_lent() {
            return Err(Error::denied(format!(
                "path `{path}` is beneath lent mount `{}`; a component loads from a standing mount alone",
                root.name
            )));
        }
        if root.deployment_writable() {
            return Err(Error::denied(format!(
                "path `{path}` is beneath the writable mount `{}`; a component loads from a \
                 read-only mount alone",
                root.name
            )));
        }
        if !self.paths.iter().any(|mount| std::ptr::eq(mount.as_ref(), &raw const **root)) {
            return Err(Error::denied(format!(
                "path `{path}` is beneath mount `{}`, which the deployment does not name in \
                 `plugins.paths`",
                root.name
            )));
        }
        if !plain_subpath(subpath) {
            return Err(Error::invalid(format!(
                "component path `{path}` is not a plain relative path within a mount"
            )));
        }
        Ok((Arc::clone(&root.dir), subpath.to_owned()))
    }
}

// The registry a load names is parsed before the caller's `hosts` are read,
// so a malformed one is invalid whatever that list holds. It is held as the
// fetch's first request dials it. A name can parse and still make no URL,
// as one with a port past 65535 does.
fn check_registry(endpoint: &str, caller: &Grants) -> Result<(), Error> {
    let invalid = |error: &dyn std::fmt::Display| {
        Error::invalid(format!("registry `{endpoint}` is not a valid name: {error}"))
    };
    let registry = endpoint.parse::<Registry>().map_err(|error| invalid(&error))?;
    let url = registry::metadata_url(&registry).map_err(|error| invalid(&error))?;
    if registry::reaches(caller, &url) {
        Ok(())
    } else {
        Err(Error::denied(format!(
            "registry `{endpoint}` is a host the loading guest's grants do not reach"
        )))
    }
}

// The root `path` lies beneath as wasi-libc resolves a guest's opens: the
// longest name prefix, else `.`.
fn beneath<'a, T>(
    roots: &'a [T], path: &'a str, name: impl Fn(&T) -> &str,
) -> Option<(&'a T, &'a str)> {
    roots
        .iter()
        .filter_map(|root| {
            let name = name(root);
            if path == name {
                // kept so the plain-subpath refusal names the mount
                return Some((root, ""));
            }
            let subpath = path.strip_prefix(name)?.strip_prefix('/')?;
            Some((root, subpath))
        })
        .max_by_key(|(root, _)| name(root).len())
        .or_else(|| roots.iter().find(|root| name(root) == ".").map(|root| (root, path)))
}

// The registry already refuses a mount at or beneath a writable one.
// Here we refuse the inverse overlap, but only for mounts that supply code.
fn check_mounts(mounts: &MountRegistry, paths: &[Arc<Mount>]) -> anyhow::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for mount in mounts.entries().iter().filter(|mount| mount.writable()) {
        let code = mounts
            .beneath(&mount.host_path, |entry| {
                paths.iter().any(|path| std::ptr::eq(path.as_ref(), entry))
            })
            .with_context(|| {
                format!("resolving mount `{}` at {}", mount.name, mount.host_path.display())
            })?;
        if let Some((code, _)) = code {
            bail!(
                "writable mount `{}` ({}) lies beneath the read-only mount `{}` ({}) named in \
                 `plugins.paths`: a component beneath it could be written through one and \
                 loaded through the other",
                mount.name,
                mount.host_path.display(),
                code.name,
                code.host_path.display()
            );
        }
    }

    Ok(())
}

/// Loaded plugin: routed identity, content digest, and what it exports.
#[derive(Clone, Debug)]
pub struct Plugin {
    id: GuestId,
    digest: Digest,
    exports: Arc<[String]>,
}

impl Plugin {
    #[must_use]
    pub(crate) fn of<B: 'static>(guest: &Guest<B>) -> Self {
        Self {
            id: guest.id().clone(),
            digest: guest.digest(),
            exports: Arc::clone(guest.exports()),
        }
    }

    /// Routed identity for host-mediated dispatch.
    #[must_use]
    pub const fn id(&self) -> &GuestId {
        &self.id
    }

    /// The content digest of the bytes the guest was loaded from.
    #[must_use]
    pub const fn digest(&self) -> Digest {
        self.digest
    }

    /// The names the component exports, as [`Guest::exports`] lists them.
    #[must_use]
    pub fn exports(&self) -> &[String] {
        &self.exports
    }
}

/// A load that loaded nothing because its precondition did not hold.
///
/// The bytes missed the load's pin, or a guest is active under the name from
/// other bytes.
#[derive(Clone, Debug)]
pub struct LoadConflict {
    found: Digest,
    current: Option<Plugin>,
}

impl LoadConflict {
    pub(crate) const fn new(found: Digest, current: Option<Plugin>) -> Self {
        Self { found, current }
    }

    /// The digest of the bytes the location names.
    #[must_use]
    pub const fn found(&self) -> Digest {
        self.found
    }

    /// The guest active under the name, `None` when none is.
    #[must_use]
    pub const fn current(&self) -> Option<&Plugin> {
        self.current.as_ref()
    }
}
