//! Open a version-control location rooted at a preopen lent by the caller.

wit_bindgen::generate!({
    world: "lent-location",
    path: "wit",
});

struct LentLocation;

export!(LentLocation);

impl exports::omnia_test::link::vcs_workspace::Guest for LentLocation {
    async fn vcs(_target: String) {
        omnia_sdk::vcs::init("build")
            .await
            .expect("using the held VCS location")
            .expect("new repository");
    }
}
