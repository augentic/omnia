//! The `default` locker through the `omnia_sdk::vault` forms that borrow
//! their arguments.
//!
//! - The secret the host seeded reads back.
//! - `names` walks a listing longer than one page, each name once and in
//!   order.
//! - `kept` is left for the host to read back.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::vault;

omnia_sdk::command::export!(scenario);

async fn scenario() {
    let locker = vault::default().await.expect("open the default locker");

    let seeded = locker.read("seeded").await.expect("read");
    assert_eq!(seeded.as_deref(), Some(&b"from-host"[..]));
    locker.write("kept", b"v").await.expect("write");

    // the host seeded more names under `bulk-` than one page holds
    let names = locker.names("bulk-").await.expect("names");
    assert_eq!(names.len(), 1_001, "names missed a page");
    assert_eq!((names[0].as_str(), names[1_000].as_str()), ("bulk-0000", "bulk-1000"));
    assert!(names.is_sorted_by(|a, b| a < b), "names repeated or reordered a name");
}
