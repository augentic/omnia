//! Lend a directory to a guest using another host interface.

use omnia_sdk::mounts::lend_directory;

wit_bindgen::generate!({
    world: "lending-integrations",
    path: "wit",
});

omnia_sdk::command::export!(scenario);

async fn scenario() {
    use crate::omnia_test::link::vcs_workspace::vcs;
    use crate::omnia_test::link::workspace_consumer::{load, model};
    let args = wasip3::cli::environment::get_arguments();
    match args.get(1).map(String::as_str) {
        Some("model") => {
            let _build = lend_directory("project/work", "consumer", "build", true)
                .await
                .expect("lending a writable workspace");
            let _read = lend_directory("project/read", "consumer", "read", false)
                .await
                .expect("lending a read-only workspace");
            model("consumer".into()).await;
        }
        Some("load") => {
            let _build = lend_directory("project/work", "consumer", "build", true)
                .await
                .expect("lending a writable directory");
            let _read = lend_directory("code", "consumer", "read", false)
                .await
                .expect("lending a read-only directory");
            load("consumer".into()).await;
        }
        Some("vcs") => {
            let _build = lend_directory("project/work", "consumer", "build", true)
                .await
                .expect("lending a writable directory");
            std::fs::rename("project/work", "project/held").expect("moving the lent root");
            std::fs::rename("project/replacement", "project/work").expect("replacing its path");
            vcs("consumer".into()).await;
        }
        _ => panic!("expected a scenario name, got {args:?}"),
    }
}
