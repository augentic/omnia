//! The guest asks to write both mounts, but only `data` is writable.

omnia_sdk::command::export!(scenario);

async fn scenario() {
    std::fs::write("data/out.txt", "done").expect("writing through `data`");

    let seed = std::fs::read_to_string("logs/seed.txt").expect("reading through `logs`");
    assert_eq!(seed, "hello");
    assert!(std::fs::write("logs/seed.txt", "changed").is_err(), "logs is read-only");
}
