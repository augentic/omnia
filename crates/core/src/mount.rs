//! Deployment mounts and each guest's resolved access to their open directories.
//!
//! [`MountRegistry`] opens deployment directories once. A guest's [`Reach`]
//! shares those entries with its own write access. Every invocation serves
//! preopens from that reach and resolves lent descriptors by directory identity,
//! never reopening the deployment's paths.

use std::collections::HashMap;
use std::fs::File;
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use cap_fs_ext::MetadataExt as _;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata};
use wasmtime_wasi::{FsPerms, OpenMode};

use crate::Grants;

/// A preopen mount resolved to a host path and writability, ready to be
/// opened into the guest sandbox and recorded in the [`MountRegistry`].
///
/// Writability maps to WASI filesystem permissions when the registry opens
/// the mount, keeping wasmtime types out of the mount API.
#[derive(Clone, Debug)]
pub struct ResolvedPreopen {
    /// Guest-visible name returned by `preopens.get-directories()`.
    pub name: String,
    /// Absolute host path of the mount root.
    pub host_path: PathBuf,
    /// Whether the mount permits writes; read-only otherwise.
    pub writable: bool,
}

/// A single resolved mount: one record in the [`MountRegistry`].
///
/// Holds the cap-std [`Dir`] for bounded `read`/`list`/`write` confined to the
/// mount, plus the canonical `host_path` of the mount root. A lent descriptor
/// is matched back to this entry by directory identity (`identity`).
#[derive(Clone)]
pub struct Mount {
    /// Guest-visible name returned by `preopens.get-directories()`.
    pub name: String,
    /// Canonical host path of the mount root.
    pub host_path: PathBuf,
    /// Host-side capability handle to the mount root.
    pub dir: Arc<Dir>,
    /// Directory identity `(device, inode)`, used to match a lent descriptor
    /// back to this entry.
    pub identity: (u64, u64),
    access: Access,
}

// The preopens a mount serves, each shared by every store it reaches and
// opened from the one handle, so no path is reopened.
#[derive(Clone)]
enum Access {
    ReadOnly(wasmtime_wasi::filesystem::Dir),
    Writable {
        read_write: wasmtime_wasi::filesystem::Dir,
        // for a guest whose grants do not ask to write
        read_only: wasmtime_wasi::filesystem::Dir,
    },
}

impl Mount {
    /// Whether the deployment permits writes to this mount.
    #[must_use]
    pub const fn writable(&self) -> bool {
        matches!(self.access, Access::Writable { .. })
    }
}

/// The deployment's startup-validated mount catalog.
///
/// Holds each directory open with its deployment write policy. A host authorizing
/// a guest's lent descriptor uses the invocation's [`Reach::lookup`] instead of
/// this complete catalog.
#[derive(Clone, Default)]
pub struct MountRegistry {
    entries: Vec<Arc<Mount>>,
}

impl MountRegistry {
    /// Open every resolved preopen and build the registry, the startup gate
    /// for a mount that cannot be served safely.
    ///
    /// - Each host path is canonicalised, so the path a mount reports passes
    ///   through no symlink a guest could replace.
    /// - Each directory is opened once. Every store preopens that handle, so
    ///   a mount stays the directory it was at startup whatever moves to its
    ///   path.
    /// - Preopens sharing a guest-visible name collapse to the last, so a CLI
    ///   `--mount` layered after a manifest `[[mount]]` overrides it rather
    ///   than being shadowed by wasi-libc's first-match resolution. The
    ///   discarded mount's host path is never opened.
    /// - A mount at or beneath another writable mount is refused, told by
    ///   directory identity, since a guest writing through the outer mount
    ///   could rearrange the inner one.
    ///
    /// # Errors
    ///
    /// Returns an error if a mount's host path cannot be resolved or opened
    /// as a directory, if its metadata cannot be read, or if it lies at or
    /// beneath another writable mount.
    pub fn open(preopens: Vec<ResolvedPreopen>) -> Result<Self> {
        let preopens = dedup_last_wins(preopens);
        let mut entries = Vec::with_capacity(preopens.len());
        for preopen in preopens {
            let host_path = std::fs::canonicalize(&preopen.host_path).with_context(|| {
                format!("resolving mount `{}` at {}", preopen.name, preopen.host_path.display())
            })?;
            let dir =
                Dir::open_ambient_dir(&host_path, ambient_authority()).with_context(|| {
                    format!("opening mount `{}` at {}", preopen.name, host_path.display())
                })?;
            let meta = dir
                .dir_metadata()
                .with_context(|| format!("reading metadata for mount `{}`", preopen.name))?;
            let share = || {
                dir.try_clone()
                    .map(cap_std::fs::Dir::into_std_file)
                    .with_context(|| format!("sharing mount `{}`", preopen.name))
            };
            let serve = |perms, mode| -> Result<_> {
                Ok(wasmtime_wasi::filesystem::Dir::new(share()?, perms, mode, false))
            };
            let read_only = serve(FsPerms::ReadOnly, OpenMode::READ)?;
            let access = if preopen.writable {
                Access::Writable {
                    read_write: serve(FsPerms::ReadWrite, OpenMode::READ | OpenMode::WRITE)?,
                    read_only,
                }
            } else {
                Access::ReadOnly(read_only)
            };
            entries.push(Arc::new(Mount {
                name: preopen.name,
                host_path,
                dir: Arc::new(dir),
                identity: (meta.dev(), meta.ino()),
                access,
            }));
        }

        let registry = Self { entries };
        registry.refuse_nested()?;
        Ok(registry)
    }

    // A guest writing through a writable mount can rename, remove, or link
    // anything beneath it, so it could rearrange another mount there for
    // whatever reads that mount by path. A mount is compared with the others
    // by position, so one sharing a writable mount's directory is refused too.
    fn refuse_nested(&self) -> Result<()> {
        for (index, mount) in self.entries.iter().enumerate() {
            let lineage = Self::ancestry(&mount.host_path).with_context(|| {
                format!("resolving mount `{}` at {}", mount.name, mount.host_path.display())
            })?;
            let outer = self.entries.iter().enumerate().find(|(other, outer)| {
                *other != index && outer.writable() && lineage.contains(&outer.identity)
            });
            if let Some((_, outer)) = outer {
                let access = if mount.writable() { "writable" } else { "read-only" };
                bail!(
                    "the {access} mount `{}` ({}) lies at or beneath the writable mount `{}` \
                     ({}): a guest writing through `{}` could rearrange it",
                    mount.name,
                    mount.host_path.display(),
                    outer.name,
                    outer.host_path.display(),
                    outer.name
                );
            }
        }
        Ok(())
    }

    /// The deployment's registered mounts, shared with each guest's [`Reach`].
    #[must_use]
    pub fn entries(&self) -> &[Arc<Mount>] {
        &self.entries
    }

    /// Whether a host directory is at, beneath, or above any deployment mount.
    ///
    /// The directory must be absolute and already exist. Symlinks are followed,
    /// and read-only mounts count. The answer describes the directories as
    /// resolved during the check.
    ///
    /// Only the ancestry of the resolved paths is compared. A separate bind
    /// mount of a subdirectory can hide its common ancestry.
    ///
    /// # Errors
    ///
    /// Returns an [`anyhow::Error`] if the directory is invalid or cannot be
    /// resolved, or a mount's ancestry is needed but its startup directory
    /// can no longer be identified at its recorded path.
    pub fn overlaps(&self, directory: &Path) -> Result<bool> {
        let lineage = Lineage::directory(directory)?;
        if self.entries.iter().any(|mount| lineage.contains(mount.identity)) {
            return Ok(true);
        }

        let identity = lineage.dirs[0].1;
        for mount in &self.entries {
            let ancestry = Lineage::directory(&mount.host_path).with_context(|| {
                format!("resolving mount `{}` at {}", mount.name, mount.host_path.display())
            })?;
            if ancestry.dirs[0].1 != mount.identity {
                bail!("mount `{}` no longer names its startup directory", mount.name);
            }
            if ancestry.contains(identity) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The nearest mount `keep` admits that `path` lies at or beneath, with
    /// the rest of `path` below that mount's root.
    ///
    /// Told by directory identity, not by spelling, so a second path to one
    /// directory is the same directory here. A symlink in `path` is
    /// followed, so one that leads into another mount places `path` there.
    /// A path that does not exist yet is placed by its nearest existing
    /// ancestor, so a directory a guest could create through a writable
    /// mount is beneath it before it is there. What lies below that ancestor
    /// is kept as spelled.
    ///
    /// # Errors
    ///
    /// Returns an error if no ancestor of `path` exists, or one cannot be
    /// identified.
    pub fn beneath(
        &self, path: &Path, keep: impl Fn(&Mount) -> bool,
    ) -> Result<Option<(&Mount, PathBuf)>> {
        Ok(Lineage::of(path)?
            .beneath(&self.entries, |mount| keep(mount))
            .map(|(mount, rest)| (mount.as_ref(), rest)))
    }

    // the identity of `path`'s nearest existing ancestor and of every
    // directory above it
    fn ancestry(path: &Path) -> Result<Vec<(u64, u64)>> {
        Ok(Lineage::of(path)?.dirs.into_iter().map(|(_, identity)| identity).collect())
    }
}

/// A guest's resolved mounts, shared by its invocations.
///
/// Entries retain the deployment's directory handles and write policy while
/// recording the access granted to this guest. Consumers use the current
/// invocation's reach rather than resolving grants again.
pub struct Reach {
    entries: Vec<ReachedMount>,
}

impl Reach {
    pub(crate) fn new(mounts: &MountRegistry, grants: &Grants) -> Self {
        Self {
            entries: mounts
                .entries()
                .iter()
                .filter(|mount| grants.allows_mount(&mount.name))
                .map(|mount| ReachedMount {
                    mount: Arc::clone(mount),
                    writable: mount.writable() && grants.allows_mount_write(&mount.name),
                })
                .collect(),
        }
    }

    /// The mounts this guest reaches, in deployment order.
    #[must_use]
    pub fn entries(&self) -> &[ReachedMount] {
        &self.entries
    }

    /// The reached mount whose directory is `directory`, if any.
    ///
    /// Identity is read from the open handle, not from a path the guest supplies.
    ///
    /// # Errors
    ///
    /// Returns an [`std::io::Error`] if the handle's metadata cannot be read.
    pub fn lookup(&self, directory: &File) -> std::io::Result<Option<&ReachedMount>> {
        let meta = Metadata::from_file(directory)?;
        Ok(self.entries.iter().find(|mount| mount.identity == (meta.dev(), meta.ino())))
    }

    /// The nearest reached mount `keep` admits above the host `path`, with its relative subpath.
    ///
    /// Follows symlinks and matches directory identities, including the nearest
    /// existing ancestor of a path that does not yet exist. Guest-visible path
    /// prefixes are not host paths and are not resolved by this method.
    ///
    /// # Errors
    ///
    /// Returns an [`anyhow::Error`] if no ancestor exists or an ancestor cannot
    /// be identified.
    pub fn beneath(
        &self, path: &Path, keep: impl Fn(&ReachedMount) -> bool,
    ) -> Result<Option<(&ReachedMount, PathBuf)>> {
        Ok(Lineage::of(path)?.beneath(&self.entries, keep))
    }
}

/// One deployment mount with a guest's effective access.
///
/// Dereferencing exposes the deployment mount's name, path and directory handle.
/// [`writable`](Self::writable) reports guest access, while
/// [`deployment_writable`](Self::deployment_writable) reports deployment policy.
pub struct ReachedMount {
    mount: Arc<Mount>,
    writable: bool,
}

impl ReachedMount {
    /// Whether this guest may write to the mount.
    #[must_use]
    pub const fn writable(&self) -> bool {
        self.writable
    }

    /// Whether the deployment permits writes, even if this guest cannot write.
    ///
    /// The guest loader refuses code from a deployment-writable mount.
    #[must_use]
    pub fn deployment_writable(&self) -> bool {
        self.mount.writable()
    }

    pub(crate) fn preopen(&self) -> &wasmtime_wasi::filesystem::Dir {
        match &self.mount.access {
            Access::ReadOnly(preopen) => preopen,
            Access::Writable {
                read_write,
                read_only,
            } => {
                if self.writable {
                    read_write
                } else {
                    read_only
                }
            }
        }
    }
}

impl Deref for ReachedMount {
    type Target = Mount;

    fn deref(&self) -> &Self::Target {
        &self.mount
    }
}

// Where a path stands: resolved through its nearest existing ancestor, with
// each directory from that ancestor up and its identity, nearest first.
struct Lineage {
    resolved: PathBuf,
    dirs: Vec<(PathBuf, (u64, u64))>,
}

impl Lineage {
    fn contains(&self, identity: (u64, u64)) -> bool {
        self.dirs.iter().any(|(_, id)| *id == identity)
    }

    fn beneath<'a, T: Deref<Target = Mount>>(
        &self, entries: &'a [T], keep: impl Fn(&T) -> bool,
    ) -> Option<(&'a T, PathBuf)> {
        for (dir, id) in &self.dirs {
            if let Some(mount) = entries.iter().find(|mount| mount.identity == *id && keep(mount)) {
                let rest = self.resolved.strip_prefix(dir).unwrap_or(&self.resolved);
                return Some((mount, rest.to_path_buf()));
            }
        }
        None
    }

    fn of(path: &Path) -> Result<Self> {
        let absolute = std::path::absolute(path)
            .with_context(|| format!("placing {} in the current directory", path.display()))?;
        let existing = absolute
            .ancestors()
            .find(|dir| dir.exists())
            .with_context(|| format!("no ancestor of {} exists", absolute.display()))?;
        let canonical =
            existing.canonicalize().with_context(|| format!("resolving {}", existing.display()))?;
        let below = absolute.strip_prefix(existing).unwrap_or_else(|_| Path::new(""));
        Self::canonical(canonical, below)
    }

    fn directory(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            bail!("{} is not an absolute path", path.display());
        }
        let canonical =
            path.canonicalize().with_context(|| format!("resolving {}", path.display()))?;
        let meta = std::fs::metadata(&canonical)
            .with_context(|| format!("identifying {}", canonical.display()))?;
        if !meta.is_dir() {
            bail!("{} is not a directory", path.display());
        }
        Self::canonical(canonical, Path::new(""))
    }

    fn canonical(canonical: PathBuf, below: &Path) -> Result<Self> {
        let dirs = canonical
            .ancestors()
            .map(|dir| {
                let meta = std::fs::metadata(dir)
                    .with_context(|| format!("identifying {}", dir.display()))?;
                Ok((dir.to_path_buf(), (meta.dev(), meta.ino())))
            })
            .collect::<Result<_>>()?;
        let resolved = below.components().fold(canonical, |mut resolved, part| {
            resolved.push(part);
            resolved
        });
        Ok(Self { resolved, dirs })
    }
}

/// Whether `subpath` is a plain relative path: names joined by `/`, none of
/// them empty, `.`, or `..`.
///
/// A host holds a subpath a guest names beneath one of its mounts to this
/// before it opens anything. A subpath is not plain when it:
///
/// - is empty, or starts or ends with `/`;
/// - holds a `\`;
/// - holds a part the platform reads as anything but a name, such as a
///   Windows drive prefix (`C:evil`).
#[must_use]
pub fn plain_subpath(subpath: &str) -> bool {
    !subpath.contains('\\')
        && subpath.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && Path::new(subpath).components().all(|part| matches!(part, Component::Normal(_)))
}

// The winner keeps the position of its name's first occurrence, so the order
// is stable; only the value comes from the last.
fn dedup_last_wins(preopens: Vec<ResolvedPreopen>) -> Vec<ResolvedPreopen> {
    let mut deduped: Vec<ResolvedPreopen> = Vec::with_capacity(preopens.len());
    let mut index: HashMap<String, usize> = HashMap::new();
    for preopen in preopens {
        if let Some(&position) = index.get(&preopen.name) {
            deduped[position] = preopen;
        } else {
            index.insert(preopen.name.clone(), deduped.len());
            deduped.push(preopen);
        }
    }
    deduped
}

// Unit tests by design: the rule is a pure function every host that resolves
// a subpath shares, and the drive-prefix branch is reached on Windows alone.
#[cfg(test)]
mod tests {
    use super::plain_subpath;

    #[test]
    fn shapes() {
        for subpath in ["a", "a/b", "a.b/c-d", "..a", "a.."] {
            assert!(plain_subpath(subpath), "`{subpath}` is plain");
        }
        for subpath in ["", "/", "/a", "a/", "a//b", ".", "./a", "a/..", "..", "a\\b"] {
            assert!(!plain_subpath(subpath), "`{subpath}` is not plain");
        }
    }

    #[cfg(windows)]
    #[test]
    fn drive_prefix() {
        for subpath in ["C:evil", "C:"] {
            assert!(!plain_subpath(subpath), "`{subpath}` is not plain");
        }
    }
}
