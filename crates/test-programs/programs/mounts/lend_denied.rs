//! Refuse lends outside the lender's access or duplicating the target's mounts.

use omnia_sdk::mounts::lend_directory;
use test_programs::fails_with;

wit_bindgen::generate!({
    world: "lender",
    path: "wit",
});

omnia_sdk::command::export!(scenario);

async fn scenario() {
    for (path, target, name, writable, why) in [
        ("code", "writer", "build", true, "read-only"),
        ("project/work", "ungranted", "build", true, "grants do not reach"),
        ("project/work", "writer", "project", true, "duplicates"),
        ("project", "writer", "build", true, "duplicates"),
    ] {
        let error = lend_directory(path, target, name, writable)
            .await
            .expect_err("the host must refuse this lend");
        fails_with(&error, "denied", why);
    }
    assert!(!omnia_test::link::workspace::visible("writer".into()).await);
}
