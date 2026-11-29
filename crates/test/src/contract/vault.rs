//! The `omnia:vault` rows, over a [`Locker`].
//!
//! Each row writes secrets of its own, so the rows run in any order, or all
//! at once, over one locker. Every name and value is portable, as
//! `omnia:vault` defines it. The deployment must:
//!
//! - declare [`DEFAULT`](vault::DEFAULT), the rows' locker, and [`SECOND`],
//!   both empty when the rows start;
//! - leave [`UNDECLARED`] undeclared.

use omnia_sdk::vault::{self, Locker};

use super::expect_code;

/// A locker the deployment declares beside [`DEFAULT`](vault::DEFAULT).
pub const SECOND: &str = "second";

/// A locker the deployment does not declare.
pub const UNDECLARED: &str = "undeclared";

// the largest name and value every backend stores
const MAX_NAME: usize = 63;
const MAX_VALUE: usize = 16 * 1024;

/// Runs every row of this module at once.
///
/// The rows share one locker.
/// [This module](crate::contract::vault) says what a deployment must provide.
///
/// # Panics
///
/// Panics when the backend breaks a row's rule.
pub async fn all(locker: &Locker) {
    futures::join!(
        undeclared(),
        replace(locker),
        absent(locker),
        delete_absent(locker),
        listing(locker),
        named(locker),
        portable(locker),
    );
}

/// Opening a locker the deployment does not declare fails with the code
/// `not-found`.
///
/// # Panics
///
/// Panics if [`UNDECLARED`] opens or fails with another code.
pub async fn undeclared() {
    let opened = vault::open(UNDECLARED).await;

    expect_code(opened, "not-found", "opening an undeclared locker");
}

/// Setting a secret replaces the value stored under that name.
///
/// # Panics
///
/// Panics if the stored value is not the one last set.
pub async fn replace(locker: &Locker) {
    write(locker, "replace", b"one").await;
    write(locker, "replace", b"two").await;

    let stored = read(locker, "replace").await;
    assert_eq!(stored, Some(b"two".to_vec()), "a set kept the old value");
}

/// Reading an absent secret returns none, and asking whether it exists
/// returns false.
///
/// # Panics
///
/// Panics if the read fails, finds a value, or reports the secret stored.
pub async fn absent(locker: &Locker) {
    assert_eq!(read(locker, "absent").await, None, "an absent secret has a value");
    assert!(!contains(locker, "absent").await, "an absent secret exists");
}

/// Deleting an absent secret succeeds, and a deleted name can be set again
/// at once.
///
/// # Panics
///
/// Panics if a delete fails, leaves the value behind, or the name cannot be
/// set again.
pub async fn delete_absent(locker: &Locker) {
    remove(locker, "delete-absent").await;
    write(locker, "delete-absent", b"v").await;
    remove(locker, "delete-absent").await;
    remove(locker, "delete-absent").await;
    assert_eq!(read(locker, "delete-absent").await, None, "a delete left the secret");

    write(locker, "delete-absent", b"back").await;

    let stored = read(locker, "delete-absent").await;
    assert_eq!(stored, Some(b"back".to_vec()), "a deleted name was not set");
}

/// Listing returns the names under a prefix, a page at a time, and a page
/// size of zero fails with the code `invalid`.
///
/// # Panics
///
/// Panics if a page holds more than one name, the pages omit or repeat a
/// name under the prefix, a name outside the prefix is listed, or a zero
/// page size succeeds or fails with another code.
pub async fn listing(locker: &Locker) {
    write(locker, "listed-a", b"v").await;
    write(locker, "listed-b", b"v").await;
    write(locker, "listed", b"v").await;

    let page = list(locker, "listed-", None, Some(1)).await;
    assert_eq!(page.secrets.len(), 1, "a page held more than its limit: {:?}", page.secrets);
    let after = page.next.expect("a second page");
    let rest = list(locker, "listed-", Some(after), Some(1)).await;
    assert_eq!(rest.next, None, "two names took more than two pages: {:?}", rest.secrets);
    let mut listed = [page.secrets, rest.secrets].concat();
    listed.sort();
    assert_eq!(listed, ["listed-a", "listed-b"], "the pages listed other names");

    let zero = locker.list_secrets(String::new(), None, Some(0)).await;
    expect_code(zero, "invalid", "a listing with a zero limit");
}

/// Two lockers keep the same secret name apart.
///
/// A listing of one locker returns none of the other's names.
///
/// # Panics
///
/// Panics if a write or a listing through one locker reaches another.
pub async fn named(locker: &Locker) {
    let second = open(SECOND).await;
    write(locker, "named", b"own").await;
    assert_eq!(read(&second, "named").await, None, "a second locker saw the secret");

    write(&second, "named", b"second").await;
    write(&second, "second-only", b"own").await;

    let own = read(locker, "named").await;
    assert_eq!(own, Some(b"own".to_vec()), "a second locker overwrote the secret");
    assert_eq!(read(&second, "named").await, Some(b"second".to_vec()));
    let crossed = read(locker, "second-only").await;
    assert_eq!(crossed, None, "a second locker wrote into the rows' locker");

    let leaked = list(locker, "second-", None, Some(1)).await;
    assert!(
        leaked.secrets.is_empty(),
        "a listing crossed into the rows' locker: {:?}",
        leaked.secrets
    );
    let listed = list(&second, "", None, None).await;
    assert_eq!(listed.next, None, "the second locker's names did not fit on one page");
    let mut names = listed.secrets;
    names.sort();
    assert_eq!(names, ["named", "second-only"], "a listing crossed lockers");

    let default = vault::default().await.expect("open the default locker");
    let default = read(&default, "named").await;
    assert_eq!(default, Some(b"own".to_vec()), "the rows' locker is not `default`");
}

/// A 63-character name and a 16 `KiB` value, the largest every backend must
/// take, work like any other.
///
/// # Panics
///
/// Panics if a call on the secret fails or reads back another value.
pub async fn portable(locker: &Locker) {
    let name = "a".repeat(MAX_NAME);
    let value = vec![b'v'; MAX_VALUE];
    write(locker, &name, &value).await;
    assert_eq!(read(locker, &name).await, Some(value), "a portable secret read back changed");
    assert!(contains(locker, &name).await, "a stored secret is absent");

    remove(locker, &name).await;

    assert_eq!(read(locker, &name).await, None, "a delete left the portable secret");
    assert!(!contains(locker, &name).await, "a deleted secret exists");
}

async fn write(locker: &Locker, name: &str, value: &[u8]) {
    let written = locker.write(name, value).await;
    written.unwrap_or_else(|err| panic!("set `{name}`: {err}"));
}

async fn remove(locker: &Locker, name: &str) {
    locker.remove(name).await.unwrap_or_else(|err| panic!("delete `{name}`: {err}"));
}

async fn read(locker: &Locker, name: &str) -> Option<Vec<u8>> {
    locker.read(name).await.unwrap_or_else(|err| panic!("get `{name}`: {err}"))
}

async fn contains(locker: &Locker, name: &str) -> bool {
    locker.contains(name).await.unwrap_or_else(|err| panic!("exists `{name}`: {err}"))
}

async fn open(name: &str) -> Locker {
    vault::open(name).await.unwrap_or_else(|err| panic!("open `{name}`: {err}"))
}

async fn list(
    locker: &Locker, prefix: &str, after: Option<String>, limit: Option<u32>,
) -> omnia_sdk::vault::locker::Names {
    let page = locker.list_secrets(prefix.to_owned(), after, limit).await;
    page.unwrap_or_else(|err| panic!("list `{prefix}`: {err}"))
}
