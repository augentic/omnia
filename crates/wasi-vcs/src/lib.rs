#![doc = include_str!("../README.md")]

mod location;
mod remotes_impl;
mod resource;
mod store_impl;
mod workspace_impl;
mod workspaces_impl;

mod generated {
    pub use omnia_wasi_types::Error;

    pub use super::workspace_impl::WorkspaceHandle;

    wasmtime::component::bindgen!({
        world: "imports",
        path: "wit",
        imports: {
            default: store | trappable,
        },
        with: {
            "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
            "wasi:filesystem": wasmtime_wasi::p3::bindings::filesystem,
            "omnia:vcs/workspace.workspace": WorkspaceHandle,
            "omnia:types/types": omnia_wasi_types::types,
        },
        trappable_error_type: {
            "omnia:types/types.error" => Error,
        },
    });
}

use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;

pub use omnia_core::FutureResult;
use omnia_core::{Grants, Host, HostCtx, HostView, Provides, StoreCtx};
use wasmtime::component::Linker;

use self::generated::omnia::vcs::types::Host as TypesHost;
pub use self::generated::omnia::vcs::types::{Conflict, Precondition};
pub use self::generated::omnia::vcs::workspace::{
    Change, ChangeKind, Entry, LogEntry, Rule, Strategy,
};
use self::generated::omnia::vcs::{remotes, store, types, workspace, workspaces};
pub use self::location::Place;
pub use self::resource::*;

/// Host-side service for `omnia:vcs`.
#[derive(Debug, HostCtx)]
#[host_ctx(client = VcsClient)]
pub struct WasiVcs;

impl<B: Provides<Self>> Host<B> for WasiVcs {
    fn add_to_linker(linker: &mut Linker<StoreCtx<B>>) -> anyhow::Result<()> {
        omnia_wasi_types::types::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?;
        types::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?;
        workspace::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?;
        store::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?;
        workspaces::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?;
        Ok(remotes::add_to_linker::<_, Self>(linker, StoreCtx::view::<Self>)?)
    }

    fn private_directories(backends: &mut B) -> Vec<PathBuf> {
        backends.borrow().private_directories()
    }
}

/// Service contract for `omnia:vcs` backends.
///
/// Each guest operation works through the [`Place`] its `location` resolved
/// to. The backend never sees a descriptor and the guest never sees a path.
/// A place for `init`, `clone`, or the working copy `add` lays down exists
/// when the backend runs, empty where nothing stood before.
///
/// The host serves the `omnia:vcs` interfaces over these methods:
///
/// - `open` calls [`head`](Self::head) to check that a workspace is at the
///   place. [`Error::NotFound`] there is a workspace with no commits.
/// - `merge` calls [`pending`](Self::pending) first, and merges only into a
///   working copy with nothing pending.
/// - `push` calls [`fetched`](Self::fetched) after a push that diverged,
///   for the commit its outcome reports.
/// - A lookup reads [`Error::NotFound`] as finding nothing. For
///   [`read`](Self::read) it means the revision is unknown.
/// - `set-bookmark` hands its precondition to [`label`](Self::label), and a
///   [`Conflict`] it returns reaches the guest as the `conflict` outcome.
/// - What these methods cannot express fails with `unsupported`: a `log`
///   with no base.
///
/// [`clone_repo`](Self::clone_repo), [`fetch`](Self::fetch), and
/// [`push`](Self::push) take the [`Grants`] of the store's guest,
/// [`Grants::all`] for a guest without a grants table. A backend refuses
/// each address the call would dial, and each redirect it would follow,
/// whose host and port [`Grants::allows_host_port`] refuses. The call fails
/// with [`Error::Denied`] before anything connects. A backend that checks
/// the host alone, through [`Grants::allows_host`], is reached only by an
/// entry that names no port.
///
/// A local address names no host, so the guest's mounts hold it instead. A
/// backend locates each one a call would dial through [`Place::locate`], a
/// push's for writing, and dials only the directory it located:
///
/// - one outside the mounts the guest holds, or a push's beneath no writable
///   mount, is [`Error::Denied`] before anything runs;
/// - one beneath a mount that holds no repository is [`Error::NotFound`];
/// - each further directory the dial reaches, such as the repository a
///   `.git` file names, is located the same way.
///
/// A backend that runs a program at a place holds what the program reaches
/// to the same mounts, or says in its own docs that it does not.
///
/// A backend picks the case of a failure by returning an [`Error`] inside
/// its `anyhow` error. The guest sees:
///
/// - [`Error::NotARepository`] and [`Error::NotFound`] as `not-found`;
/// - [`Error::Exists`] from [`init`](Self::init), [`add`](Self::add), and
///   [`clone_repo`](Self::clone_repo) as their `occupied` outcome;
/// - [`Error::Pending`] from [`merge`](Self::merge) as its `pending`
///   outcome;
/// - [`Error::Diverged`] from [`push`](Self::push) as its `diverged`
///   outcome;
/// - [`Error::Denied`] as `denied`;
/// - [`Error::Invalid`] as `invalid`;
/// - [`Error::Unsupported`] as `unsupported`;
/// - [`Error::Access`] as `unavailable`;
/// - any other failure as `other`, with its full context chain.
///
/// The `remotes` operation `clone` is `clone_repo` here, since `clone(&self,
/// ..)` would shadow [`Clone::clone`] on every backend that is `Clone`.
pub trait VcsClient: Debug + Send + Sync + 'static {
    /// The directories the backend keeps from every guest, such as its
    /// scratch space and mirrors.
    ///
    /// [`WasiVcs`] reports them as its [`Host::private_directories`], so the
    /// deployment refuses to start when a mount overlaps one. The default
    /// keeps none.
    fn private_directories(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The commit `revision` names in the repository at `repo`.
    fn resolve(&self, repo: Place, revision: String) -> FutureResult<String>;

    /// Read the [`Entry`] at `path` as committed at `revision`, without a checkout.
    ///
    /// Return `None` for an absent path. Never follow links, convert file
    /// contents or write to the repository. The host checks that `path` is
    /// a plain relative path.
    ///
    /// # Errors
    ///
    /// - [`Error::NotFound`] when `revision` names no commit.
    /// - [`Error::Invalid`] before reading a file larger than `limit` bytes.
    fn read(
        &self, repo: Place, revision: String, path: String, limit: u64,
    ) -> FutureResult<Option<Entry>>;

    /// Whether `ancestor` is in `descendant`'s history, itself included, in
    /// the repository at `repo`.
    fn descends(&self, repo: Place, ancestor: String, descendant: String) -> FutureResult<bool>;

    /// The commit the working copy at `at` is on.
    ///
    /// A working copy with no commit yet is [`Error::NotFound`], and a place
    /// that holds no working copy is [`Error::NotARepository`].
    fn head(&self, at: Place) -> FutureResult<String>;

    /// Seal every pending change at `at` as one commit, `None` when nothing
    /// is pending.
    fn commit(&self, at: Place, message: String) -> FutureResult<Option<String>>;

    /// Merge `revision` into the working copy at `at` under `policy`.
    fn merge(
        &self, at: Place, revision: String, message: String, policy: Vec<Rule>,
    ) -> FutureResult<Merged>;

    /// The first-parent chain from `revision` back to `base` in the
    /// repository at `repo`, newest first, `base` left out.
    fn log(&self, repo: Place, revision: String, base: String) -> FutureResult<Vec<LogEntry>>;

    /// A repository with no commits at `at`.
    ///
    /// A place that already holds one is [`Error::Exists`].
    fn init(&self, at: Place) -> FutureResult<()>;

    /// A working copy of `repo` at `at`, on the commit `revision` names.
    ///
    /// A place that holds anything is [`Error::Exists`].
    fn add(&self, repo: Place, at: Place, revision: String) -> FutureResult<()>;

    /// Remove the working copy at `at` and its files.
    fn remove(&self, at: Place) -> FutureResult<()>;

    /// What the working copy at `at` holds that its head does not.
    fn pending(&self, at: Place) -> FutureResult<Vec<Change>>;

    /// A clone of `url` at `at`.
    ///
    /// A place that holds anything is [`Error::Exists`].
    fn clone_repo(
        &self, url: String, at: Place, options: CloneOptions, grants: Arc<Grants>,
    ) -> FutureResult<()>;

    /// Bring `remote`'s commits and bookmarks into the repository at `repo`.
    ///
    /// `remote` is a name the repository records. Any other, an address
    /// included, is [`Error::NotFound`] naming it.
    fn fetch(&self, repo: Place, remote: String, grants: Arc<Grants>) -> FutureResult<()>;

    /// Point the bookmark `name` at `revision` in the repository at `repo`,
    /// and with `when` only while it holds.
    ///
    /// A precondition that does not hold changes nothing and returns a
    /// [`Conflict`] whose `current` is the commit the bookmark points at, or
    /// `None` when the repository has no such bookmark. The check and the
    /// move are one step, so another writer cannot land between them. A
    /// backend that cannot take them as one step fails a call with `when` as
    /// [`Error::Unsupported`], and moves nothing.
    fn label(
        &self, repo: Place, name: String, revision: String, when: Option<Precondition>,
    ) -> FutureResult<Result<(), Conflict>>;

    /// The commit the bookmark `name` points at in the repository at `repo`,
    /// in the namespace [`label`](Self::label) writes alone.
    fn labelled(&self, repo: Place, name: String) -> FutureResult<String>;

    /// The commit `remote`'s bookmark `name` pointed at when the repository
    /// at `repo` last saw it.
    ///
    /// A remote the repository does not know is [`Error::NotFound`] naming
    /// the remote, and a bookmark it has not seen is one naming the bookmark.
    fn fetched(&self, repo: Place, remote: String, name: String) -> FutureResult<String>;

    /// Send the bookmark `label` and the commits it reaches to `remote`.
    ///
    /// `remote` is a name the repository records. Any other, an address
    /// included, is [`Error::NotFound`] naming it. A remote bookmark the
    /// push would move backwards is [`Error::Diverged`].
    fn push(
        &self, repo: Place, remote: String, label: String, grants: Arc<Grants>,
    ) -> FutureResult<()>;
}

impl From<Error> for generated::Error {
    fn from(err: Error) -> Self {
        match err {
            Error::NotARepository => Self::NotFound(err.to_string()),
            Error::NotFound(name) => Self::NotFound(name),
            Error::Denied(detail) => Self::Denied(detail),
            Error::Invalid(detail) => Self::Invalid(detail),
            Error::Unsupported(detail) => Self::Unsupported(detail),
            Error::Access(detail) => Self::Unavailable(detail),
            Error::Exists(_) | Error::Pending(_) | Error::Diverged(_) => {
                Self::Other(err.to_string())
            }
            Error::Other(detail) => Self::Other(detail),
        }
    }
}

impl TypesHost for HostView<'_, dyn VcsClient> {}
