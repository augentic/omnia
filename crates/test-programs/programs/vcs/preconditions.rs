//! The `omnia_test::contract::vcs` rows over the project workspace, where a
//! bookmark moves only while its precondition holds.
//!
//! The suite's backend keeps the bookmarks under `guarded/` and checks each
//! precondition as it moves one. It cannot check one under `unchecked/` and
//! answers `unsupported`, which the rows accept.

#![cfg(target_arch = "wasm32")]

use omnia_test::contract::vcs;

omnia_sdk::command::export!(scenario);

const FIRST: &str = "sha:one";
const SECOND: &str = "sha:two";

async fn scenario() {
    let project = omnia_sdk::vcs::open(".").await.expect("open the project");

    vcs::all(&project, "guarded", FIRST, SECOND).await;
    vcs::preconditions(&project, "unchecked", FIRST, SECOND).await;
}
