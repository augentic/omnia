//! The merge outcome and clone options a [`VcsClient`](crate::VcsClient)
//! works with, and the [`Error`] it fails with.

use crate::Precondition;

/// What a merge did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// The commit the working copy is then on, `None` when a path is left in
    /// conflict.
    pub commit: Option<String>,
    /// The paths left in conflict when no commit was sealed.
    pub conflicts: Vec<String>,
}

/// Options for [`VcsClient::clone_repo`](crate::VcsClient::clone_repo).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloneOptions {
    /// Keep this many commits of history, `None` for all of it.
    pub depth: Option<u32>,
}

/// Why a backend call failed.
///
/// A backend returns one inside its `anyhow` error.
/// [`VcsClient`](crate::VcsClient) lists the `omnia:vcs` case each variant
/// reaches the guest as.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The place holds no repository or working copy.
    #[error("not a repository")]
    NotARepository,
    /// A working copy already exists at the place.
    #[error("already exists: {0}")]
    Exists(String),
    /// A revision, remote, or bookmark the repository does not know, or a
    /// local address that holds no repository.
    #[error("not found: {0}")]
    NotFound(String),
    /// A working copy holds pending changes where none may.
    #[error("pending changes: {}", .0.join(", "))]
    Pending(Vec<String>),
    /// The guest's grants or mounts refuse an address the call would dial,
    /// or the remote refused the caller or wants credentials it was not
    /// given.
    #[error("denied: {0}")]
    Denied(String),
    /// The request was rejected, and making it again fails the same way,
    /// such as a call past the backend's size limit.
    #[error("invalid: {0}")]
    Invalid(String),
    /// The backend does not serve the request, such as a call of an
    /// interface or a merge strategy it does not have, or a bookmark
    /// precondition it cannot check in the step that moves the bookmark.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The remote could not be reached, or did not answer.
    #[error("access: {0}")]
    Access(String),
    /// The remote's bookmark holds commits the pushed one does not.
    #[error("diverged: {0}")]
    Diverged(String),
    /// Any other failure, with the backend's detail.
    #[error("{0}")]
    Other(String),
}

impl Precondition {
    /// Whether the precondition holds over `current`, the commit the
    /// bookmark points at, or `None` when the repository has no such
    /// bookmark.
    #[must_use]
    pub fn holds(&self, current: Option<&str>) -> bool {
        match self {
            Self::Absent => current.is_none(),
            Self::Matches(commit) => current == Some(commit.as_str()),
        }
    }
}

impl Error {
    // The failure a backend returned, or `Other` with its full context chain
    // when it returned none.
    pub(crate) fn typed(err: anyhow::Error) -> Self {
        err.downcast().unwrap_or_else(|err| Self::Other(format!("{err:#}")))
    }
}
