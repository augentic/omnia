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
///
/// # Panics
///
/// Panics if a precondition that does not hold moves the bookmark, reports a
/// commit other than the one the bookmark points at, or fails with a code
/// other than `unsupported`, or if one that holds does not move it.
pub async fn preconditions(workspace: &Workspace, scope: &str, first: &str, second: &str) {
    let name = format!("{scope}/guarded");
    let first = first.to_owned();
    let second = second.to_owned();

    // a precondition on a bookmark the repository does not have
    let missing = set(workspace, &name, &second, Some(Precondition::Matches(first.clone()))).await;
    let Some(missing) = missing else {
        assert_eq!(pointer(workspace, &name).await, None, "a refused move created the bookmark");
        return;
    };
    assert_eq!(missing.expect_err("a match on a missing bookmark").current, None);
    assert_eq!(pointer(workspace, &name).await, None, "a conflicting move created the bookmark");

    // a creation that holds, and the same again that no longer does
    let created = set(workspace, &name, &first, Some(Precondition::Absent)).await;
    created.expect("a bookmark that needs to be absent").expect("a creation of a missing bookmark");
    assert_eq!(pointer(workspace, &name).await, Some(first.clone()), "a creation did not move");

    let again = set(workspace, &name, &second, Some(Precondition::Absent)).await;
    let again = again.expect("a bookmark that needs to be absent");
    assert_eq!(again.expect_err("a creation of an existing bookmark").current, Some(first.clone()));
    assert_eq!(pointer(workspace, &name).await, Some(first.clone()), "a conflicting move moved");

    // a stale commit, then the current one
    let stale = set(workspace, &name, &first, Some(Precondition::Matches(second.clone()))).await;
    let stale = stale.expect("a bookmark that needs another commit");
    assert_eq!(stale.expect_err("a move from a stale commit").current, Some(first.clone()));
    assert_eq!(pointer(workspace, &name).await, Some(first.clone()), "a stale move moved");

    let current = set(workspace, &name, &second, Some(Precondition::Matches(first.clone()))).await;
    current.expect("a bookmark that needs its commit").expect("a move from the current commit");
    assert_eq!(pointer(workspace, &name).await, Some(second.clone()), "a held move stayed put");

    // no precondition moves it regardless
    let forced = set(workspace, &name, &first, None).await;
    forced.expect("an unconditional move").expect("an unconditional move has no conflict");
    assert_eq!(pointer(workspace, &name).await, Some(first), "an unconditional move stayed put");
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
