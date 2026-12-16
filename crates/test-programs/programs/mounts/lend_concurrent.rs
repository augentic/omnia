//! Hold two distinct lends for concurrent calls to one guest.

use omnia_sdk::mounts::lend_directory;
use test_programs::fails_with;

use crate::omnia_test::link::workspace::meet;

wit_bindgen::generate!({
    world: "lender",
    path: "wit",
});

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let _east = lend_directory("project/east", "writer", "east", true).await.expect("lending east");
    let error = lend_directory("project/west", "writer", "east", true)
        .await
        .expect_err("one target cannot hold two lends named east");
    fails_with(&error, "denied", "already has a lend");
    let _west = lend_directory("project/west", "writer", "west", true).await.expect("lending west");
    futures::join!(meet("writer".into(), "east".into()), meet("writer".into(), "west".into()));
}
