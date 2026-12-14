//! Raw bindings over the writable `data` mount the guest's grants reach
//! read-only: a workspace opens there and reads, and `init` and a change
//! through the handle are `denied` as read-only.

use omnia_sdk::vcs::store;
use omnia_sdk::vcs::types::{Error, Location};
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
    denied(workspace.commit("seal it".to_owned()).await.err());
    denied(store::init(at("fresh")).await.err());
}

fn denied(error: Option<Error>) {
    match error {
        Some(Error::Denied(detail)) if detail.contains("read-only") => {}
        other => panic!("expected `denied` as read-only, got {other:?}"),
    }
}
