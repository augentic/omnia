//! An intervening guest's call does not forward the original caller's lends.

wit_bindgen::generate!({
    world: "lender",
    path: "wit",
});

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let _lend = omnia_sdk::mounts::lend_directory("project/work", "writer", "build", true)
        .await
        .expect("lending build");
    assert!(!omnia_test::link::workspace::visible("observer".into()).await);
    assert!(omnia_test::link::workspace::visible("writer".into()).await);
}
