//! Lend a writable build directory for the first call but not the second.

wit_bindgen::generate!({
    world: "lender",
    path: "wit",
});

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let lend = omnia_sdk::mounts::lend_directory("project/work", "writer", "build", true)
        .await
        .expect("lending a writable directory");
    omnia_test::link::workspace::write("writer".into(), true).await;
    drop(lend);
    omnia_test::link::workspace::write("writer".into(), false).await;
}
