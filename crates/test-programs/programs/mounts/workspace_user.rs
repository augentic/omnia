//! Exercise a lent mount through model and loader imports.

use omnia_sdk::model::Request;
use omnia_sdk::plugins::{File, Source, load};
use test_programs::{fails_with, user};

wit_bindgen::generate!({
    world: "workspace-user",
    path: "wit",
});

struct WorkspaceUser;

export!(WorkspaceUser);

impl exports::omnia_test::link::workspace_consumer::Guest for WorkspaceUser {
    async fn model(_target: String) {
        let complete =
            |path| Request::builder().messages(vec![user("workspace")]).workspace(path).build();
        let answer =
            complete("build").complete().await.expect("writable completion").expect("answer");
        assert_eq!(answer.answer, "done");
        let error =
            complete("read").complete().await.expect_err("read-only workspace cannot write");
        fails_with(&error, "other", "read-only");
    }

    async fn load(_target: String) {
        for path in ["build/component.wasm", "read/component.wasm"] {
            let error = load(Source::Path(File {
                path: path.into(),
                pin: None,
            }))
            .await
            .expect_err("a lent directory cannot supply code");
            fails_with(&error, "denied", "beneath lent mount");
        }
    }
}
