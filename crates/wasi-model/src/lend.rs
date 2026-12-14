//! The workspace a guest lends to a completion, as a backend reaches it.

use std::fmt;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, anyhow, ensure};
use cap_std::fs::{Dir, Metadata, MetadataExt as _};
use futures::{FutureExt as _, future};
use omnia_core::{FutureResult, MountRegistry, plain_subpath};
use tokio::task::spawn_blocking;
use wasmtime_wasi::filesystem::Descriptor;

use crate::tool_host::DirEntry;
use crate::{Error, Location};

const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
const MAX_WRITE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LIST_ENTRIES: usize = 4096;

/// The workspace a guest lent to a completion: an open directory beneath an
/// authorized mount.
///
/// The host opens it through the mount's capability handle as the completion
/// begins, and holds it for the backend until the completion ends. The handle
/// is the authority: a guest can rename, remove, or link anything beneath its
/// mount at any moment, so a backend works through [`dir`](Self::dir) and
/// never reopens [`path`](Self::path).
#[derive(Clone)]
pub struct Lend {
    dir: Arc<Dir>,
    path: PathBuf,
    writable: bool,
}

impl Lend {
    /// A lend of `dir`, shown as `path`, that the backend may write where
    /// `writable` holds.
    ///
    /// The host builds one for each completion that lends a workspace. A
    /// [`ToolHost`](crate::ToolHost) implemented outside the host builds its
    /// own.
    #[must_use]
    pub fn new(dir: impl Into<Arc<Dir>>, path: PathBuf, writable: bool) -> Self {
        Self {
            dir: dir.into(),
            path,
            writable,
        }
    }

    /// The open directory, confined beneath its mount by cap-std.
    ///
    /// Every path the backend opens through it resolves beneath the lend and
    /// fails if it would lead out. A process backend hands the handle to the
    /// child, and binds the child's kernel boundary to it, rather than to a
    /// path the child would walk again.
    #[must_use]
    pub fn dir(&self) -> &Dir {
        &self.dir
    }

    /// Where the lend stood on the host when it resolved.
    ///
    /// For messages and logs only: it is not a capability, and what it names
    /// may have moved by the time a backend reads it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the lend lies beneath a writable mount.
    ///
    /// A backend's processes write the lend only where it does.
    #[must_use]
    pub const fn writable(&self) -> bool {
        self.writable
    }

    // The lend a guest's `location` names, once its root proves to be a mount
    // the deployment authorized. The subpath opens beneath that mount's
    // handle, which refuses any escape, so the lend can never leave it.
    pub(crate) fn resolve(
        descriptor: &Descriptor, registry: &MountRegistry, location: &Location,
    ) -> Result<Self, Error> {
        let Descriptor::Dir(dir) = descriptor else {
            return Err(Error::Denied("grants.workspace root must be a directory".to_owned()));
        };

        // cap-std's `Metadata` derives the portable `(dev, ino)` the registry keys on
        let meta = Metadata::from_file(&dir.dir).map_err(|error| {
            Error::Other(format!("reading lent workspace directory metadata: {error}"))
        })?;
        let Some(entry) = registry.match_identity(meta.dev(), meta.ino()) else {
            return Err(Error::Denied("lent workspace root is not an authorized mount".to_owned()));
        };

        let subpath = &location.subpath;
        if subpath.is_empty() {
            return Ok(Self::new(
                Arc::clone(&entry.dir),
                entry.host_path.clone(),
                entry.writable(),
            ));
        }

        if !plain_subpath(subpath) {
            return Err(Error::Invalid(format!(
                "grants.workspace subpath `{subpath}` is not a plain relative path"
            )));
        }
        let dir = entry.dir.open_dir(subpath).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
                Error::NotFound(format!("lent workspace subpath `{subpath}` holds no directory"))
            }
            io::ErrorKind::PermissionDenied => Error::Denied(format!(
                "lent workspace subpath `{subpath}` is inaccessible: {error}"
            )),
            _ => Error::Other(format!("opening lent workspace subpath `{subpath}`: {error}")),
        })?;

        Ok(Self::new(dir, entry.host_path.join(subpath), entry.writable()))
    }

    pub(crate) fn read(&self, path: String) -> FutureResult<Vec<u8>> {
        self.with_dir(move |dir| {
            let file = dir.open(&path).context("opening path in workspace")?;
            let mut buf = Vec::new();
            file.take(MAX_READ_BYTES + 1)
                .read_to_end(&mut buf)
                .context("reading path in workspace")?;

            ensure!(
                buf.len() as u64 <= MAX_READ_BYTES,
                "file `{path}` exceeds workspace read limit"
            );
            Ok(buf)
        })
    }

    pub(crate) fn list(&self, path: String) -> FutureResult<Vec<DirEntry>> {
        self.with_dir(move |dir| {
            let read_dir = if path.is_empty() || path == "." {
                dir.entries().context("listing workspace root")?
            } else {
                dir.read_dir(&path).context("listing path in workspace")?
            };

            let mut entries = Vec::new();
            for entry in read_dir {
                let entry = entry.context("reading workspace directory entry")?;
                ensure!(entries.len() < MAX_LIST_ENTRIES, "directory exceeds listing limit");

                let is_directory = entry.file_type().is_ok_and(|file_type| file_type.is_dir());
                entries.push(DirEntry {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    is_directory,
                });
            }
            Ok(entries)
        })
    }

    pub(crate) fn write(&self, path: String, bytes: Vec<u8>) -> FutureResult<()> {
        if !self.writable {
            return future::err(anyhow!("workspace is read-only")).boxed();
        }
        self.with_dir(move |dir| {
            ensure!(bytes.len() <= MAX_WRITE_BYTES, "write limit exceeded");
            dir.write(&path, &bytes).with_context(|| format!("writing `{path}` in workspace"))
        })
    }

    fn with_dir<R: Send + 'static>(
        &self, f: impl FnOnce(&Dir) -> anyhow::Result<R> + Send + 'static,
    ) -> FutureResult<R> {
        let dir = Arc::clone(&self.dir);
        async move { spawn_blocking(move || f(&dir)).await? }.boxed()
    }
}

impl fmt::Debug for Lend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lend")
            .field("path", &self.path)
            .field("writable", &self.writable)
            .finish_non_exhaustive()
    }
}
