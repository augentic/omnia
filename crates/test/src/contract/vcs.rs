//! The `omnia:vcs` rows, over a [`Workspace`].
//!
//! Each row moves bookmarks of its own, so the rows run in any order, or all
//! at once, over one repository. The deployment must:
//!
//! - open a workspace whose repository holds two distinct commits, `first`
//!   and `second`, which the rows take as commit ids;
//! - hold neither a bookmark named `scope`, a portable bookmark name the
//!   rows take, nor one beneath it.
//!
//! The interface has no call that removes a bookmark, so a row leaves the
//! bookmarks it moved. A repository that ran the rows runs them again under
//! a fresh `scope`.

use omnia_sdk::vcs::types::{Conflict, Precondition};
use omnia_sdk::vcs::{CommitId, Workspace};

use super::is_code;

/// Runs every row of this module at once.
///
/// The rows share `scope` as the prefix of each bookmark they move.
/// [This module](crate::contract::vcs) says what a deployment must provide.
///
/// # Panics
///
/// Panics when the backend breaks a row's rule.
pub async fn all(workspace: &Workspace, scope: &str, first: &str, second: &str) {
    preconditions(workspace, scope, first, second).await;
}

/// A bookmark moves only while its precondition holds, and a precondition
/// that does not hold changes nothing and names the commit found.
///
/// A backend that cannot check a precondition in the step that moves the
/// bookmark fails the call with the code `unsupported`, and moves nothing.
/// The row accepts that for any call with a precondition, and carries on
/// from the bookmark as it stands.
///
/// # Panics
///
/// Panics if a precondition that does not hold moves the bookmark, reports a
/// commit other than the one the bookmark points at, or fails with a code
/// other than `unsupported`, if one that holds does not move it, or if a
/// move without a precondition fails.
pub async fn preconditions(workspace: &Workspace, scope: &str, first: &str, second: &str) {
    let name = format!("{scope}/guarded");
    let first = first.to_owned();
    let second = second.to_owned();

    // a precondition on a bookmark the repository does not have
    step(workspace, &name, &second, Some(Precondition::Matches(first.clone()))).await;

    // a creation, and the same again once the bookmark exists
    step(workspace, &name, &first, Some(Precondition::Absent)).await;
    step(workspace, &name, &second, Some(Precondition::Absent)).await;

    // a stale commit, then the current one
    step(workspace, &name, &first, Some(Precondition::Matches(second.clone()))).await;
    step(workspace, &name, &second, Some(Precondition::Matches(first.clone()))).await;

    // no precondition moves it regardless
    step(workspace, &name, &first, None).await;
    assert_eq!(pointer(workspace, &name).await, Some(first), "an unconditional move stayed put");
}

// one move, judged against the bookmark as it stood before: it moves only
// when the precondition holds, and a refusal as `unsupported` moves nothing
async fn step(workspace: &Workspace, name: &str, revision: &str, when: Option<Precondition>) {
    let before = pointer(workspace, name).await;
    let holds = match &when {
        None => true,
        Some(Precondition::Absent) => before.is_none(),
        Some(Precondition::Matches(commit)) => before.as_ref() == Some(commit),
    };
    let unconditional = when.is_none();

    let outcome = set(workspace, name, revision, when).await;
    let after = pointer(workspace, name).await;

    match outcome {
        None => {
            assert!(!unconditional, "a move of `{name}` without a precondition was refused");
            assert_eq!(after, before, "a refused move of `{name}` moved the bookmark");
        }
        Some(outcome) if holds => {
            outcome.expect("a move whose precondition holds");
            assert_eq!(after.as_deref(), Some(revision), "a held move of `{name}` stayed put");
        }
        Some(outcome) => {
            let conflict = outcome.expect_err("a move whose precondition does not hold");
            assert_eq!(conflict.current, before, "a conflict on `{name}` named the wrong commit");
            assert_eq!(after, before, "a conflicting move of `{name}` moved the bookmark");
        }
    }
}

// the outcome of a move, `None` when the backend refused the precondition
// as `unsupported`
async fn set(
    workspace: &Workspace, name: &str, revision: &str, when: Option<Precondition>,
) -> Option<Result<(), Conflict>> {
    let moved = workspace.set_bookmark(name.to_owned(), revision.to_owned(), when).await;
    match moved.map_err(omnia_sdk::Error::from) {
        Ok(outcome) => Some(outcome),
        Err(err) => {
            assert!(is_code(&err, "unsupported"), "a move of `{name}` failed with `{err}`");
            None
        }
    }
}

async fn pointer(workspace: &Workspace, name: &str) -> Option<CommitId> {
    let found = workspace.bookmark(name.to_owned()).await;
    found.unwrap_or_else(|err| panic!("bookmark `{name}`: {err:?}"))
}
