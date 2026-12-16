//! A guest opens its project so the backend can check its private directories.

use omnia_sdk::vcs;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let _workspace = vcs::open(".").await.expect("opening the project");
}
