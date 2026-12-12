//! A lend reopens beneath the mount at a subpath, and only a plain relative
//! path to a directory inside the mount is lent.
//!
//! - Over the raw bindings, malformed subpaths are `invalid`, a file is
//!   `not-found` and an escaping symlink is `denied`, all at `complete`
//!   before the backend runs.
//! - Lending a subdirectory of the mount (not the root) reopens beneath it.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::model::{Model, Request, types};
use omnia_sdk::wit_stream;
use test_programs::{raw_model, raw_request, user};
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, OpenFlags, PathFlags};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let directories = preopens::get_directories();
    let root = directories
        .iter()
        .find(|(_, name)| name == ".")
        .map(|(dir, _)| dir)
        .expect("host mounts `.`");

    refused(root).await;

    // the `./` prefix, so `.` is the preopen rather than a stray character of `nested`
    let request =
        Request::builder().messages(vec![user("workspace")]).workspace("./nested").build();
    let reply =
        request.complete().await.expect("the completion runs").expect("subpath tools answer");
    assert_eq!(reply.answer, "done");
}

async fn refused(root: &Descriptor) {
    let model = raw_model().await;
    for subpath in
        ["../escape", "/abs", "docs\\guides", "docs//guides", ".", "..", "a/../b", "./a", "a/"]
    {
        let error = lend(&model, root, subpath).await;
        assert!(
            matches!(error, types::Error::Invalid(ref detail) if detail.contains("not a plain relative path")),
            "`{subpath}`: unexpected: {error:?}"
        );
    }

    let file = root
        .open_at(
            PathFlags::empty(),
            "plain.txt".to_owned(),
            OpenFlags::CREATE,
            DescriptorFlags::READ | DescriptorFlags::WRITE,
        )
        .await
        .expect("create a file");
    drop(file);
    root.symlink_at("..".to_owned(), "up".to_owned()).await.expect("plant an escaping symlink");

    for subpath in ["plain.txt", "up"] {
        let error = lend(&model, root, subpath).await;
        assert!(
            matches!(
                (subpath, &error),
                ("plain.txt", types::Error::NotFound(_)) | ("up", types::Error::Denied(_))
            ),
            "`{subpath}`: unexpected: {error:?}"
        );
    }
}

// the error a raw lend of `subpath` beneath `root` fails with
async fn lend(model: &Model, root: &Descriptor, subpath: &str) -> types::Error {
    let grants = types::Grants {
        workspace: Some(types::WorkspaceGrant {
            location: types::Location {
                root,
                subpath: subpath.to_owned(),
            },
            worker: None,
        }),
    };
    let (results, results_rx) = wit_stream::new();
    let error =
        model.complete(raw_request(vec![], grants), results_rx).await.expect_err("subpath refused");
    drop(results);
    error
}
