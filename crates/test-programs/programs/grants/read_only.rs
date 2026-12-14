//! The guest reads the writable `data` mount its grants reach read-only,
//! and each write it tries there fails: a new file, a change to the file it
//! read, and a new directory.

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let seed = std::fs::read_to_string("data/seed.txt").expect("reading through `data`");
    assert_eq!(seed, "hello", "the guest reads the mount");

    assert!(std::fs::write("data/planted.txt", "planted").is_err(), "a new file is refused");
    assert!(std::fs::write("data/seed.txt", "changed").is_err(), "a change is refused");
    assert!(std::fs::create_dir("data/hooks").is_err(), "a new directory is refused");
}
