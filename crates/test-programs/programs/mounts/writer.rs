//! Write through a lent preopen while keeping the standing project read-only.

wit_bindgen::generate!({
    world: "writer",
    path: "wit",
});

struct Writer;

export!(Writer);

impl exports::omnia_test::link::workspace::Guest for Writer {
    async fn write(_target: String, lent: bool) {
        if lent {
            std::fs::write("build/output", "built").expect("writing through the lend");
            let err = std::fs::write("project/beside", "denied")
                .expect_err("the project outside the lend remains read-only");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        } else {
            let preopens = wasip3::filesystem::preopens::get_directories();
            assert!(!preopens.iter().any(|(_, name)| name == "build"));
        }
    }
}
