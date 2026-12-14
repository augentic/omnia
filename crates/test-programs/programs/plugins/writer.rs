//! Exports `omnia-test:link/ops` for a guest loaded by path. `ping-async`
//! reads the seed in the `data` mount, tries to write `message` beside it,
//! and answers whether the write landed.

wit_bindgen::generate!({
    world: "echoer",
    path: "wit",
});

struct Writer;

export!(Writer);

impl exports::omnia_test::link::ops::Guest for Writer {
    fn ping(target: String, message: String) -> String {
        format!("{target} pong: {message}")
    }

    // Filesystem calls wait on WASI 0.3's async imports, which only an
    // async-typed export may block on.
    async fn ping_async(target: String, message: String) -> String {
        let seed = std::fs::read_to_string("data/seed.txt").expect("reading through `data`");
        assert_eq!(seed, "hello", "the guest reads the mount");

        match std::fs::write("data/out.txt", &message) {
            Ok(()) => format!("{target} wrote: {message}"),
            Err(_) => format!("{target} refused: {message}"),
        }
    }
}
