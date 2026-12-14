//! Reports the mounts held by one registration of a dynamically loaded guest.

wit_bindgen::generate!({
    world: "echoer",
    path: "wit",
});

struct Reporter;

export!(Reporter);

impl exports::omnia_test::link::ops::Guest for Reporter {
    fn ping(_target: String, _message: String) -> String {
        let mut names: Vec<String> = wasip3::filesystem::preopens::get_directories()
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        names.sort();
        names.join(" ")
    }

    async fn ping_async(target: String, message: String) -> String {
        Self::ping(target, message)
    }
}
