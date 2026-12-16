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

    async fn visible(target: String) -> bool {
        if target == "observer" {
            return omnia_test::link::workspace::visible("writer".into()).await;
        }
        wasip3::filesystem::preopens::get_directories().iter().any(|(_, name)| name == "build")
    }

    async fn meet(_target: String, side: String) {
        let peer = if side == "east" { "west" } else { "east" };
        std::fs::write(format!("{side}/ready"), "").expect("writing to my lend");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !std::fs::exists(format!("{peer}/ready")).expect("reading the other lend") {
            assert!(std::time::Instant::now() < deadline, "the other call did not reach its lend");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
