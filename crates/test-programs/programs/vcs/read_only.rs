//! Raw bindings over the writable `data` mount the guest's grants reach
//! read-only: a workspace opens there and reads, and `init` and a change
//! through the handle are `denied` as read-only.

use omnia_sdk::vcs::types::{Error, Location};
use omnia_sdk::vcs::{Entry, store};
use wasip3::filesystem::preopens;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let directories = preopens::get_directories();
    let (data, _) =
        directories.iter().find(|(_, name)| name == "data").expect("the grants reach `data`");
    let at = |subpath: &str| Location {
        root: data,
        subpath: subpath.to_owned(),
    };

    let workspace = store::open(at("")).await.expect("open beneath the mount");
    assert_eq!(workspace.head().await.expect("read the head"), Some("head-sha".to_owned()));

    // read a commit without changing the working copy
    let read = |path: &str, limit| workspace.read("past".to_owned(), path.to_owned(), limit);
    assert!(matches!(
        read("data/file", 3).await,
        Ok(Some(Entry::File(bytes))) if bytes == b"\xff\0\n"
    ));
    assert!(matches!(read("data/file", 2).await, Err(Error::Invalid(_))));
    assert!(matches!(
        read("link", 8).await,
        Ok(Some(Entry::Link(target))) if target == "data/file"
    ));
    for path in ["data", "submodule"] {
        assert!(matches!(read(path, 8).await, Ok(Some(Entry::Other))));
    }
    assert!(matches!(read("missing", 8).await, Ok(None)));
    assert!(matches!(
        workspace.read("unknown".to_owned(), "data/file".to_owned(), 8).await,
        Err(Error::NotFound(_))
    ));

    // invalid paths never reach the backend
    for path in ["", "/abs", ".", "..", "a/./b", "a/../b", "a/", "a//b", "a\\b"] {
        assert!(matches!(read(path, 8).await, Err(Error::Invalid(_))), "{path:?}");
    }

    denied(workspace.commit("seal it".to_owned()).await.err());
    denied(store::init(at("fresh")).await.err());
}

fn denied(error: Option<Error>) {
    match error {
        Some(Error::Denied(detail)) if detail.contains("read-only") => {}
        other => panic!("expected `denied` as read-only, got {other:?}"),
    }
}
