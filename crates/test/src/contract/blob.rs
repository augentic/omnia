//! The `omnia:blobstore` rows.
//!
//! Each row uses containers of its own, so the rows run in any order, or all
//! at once, over one store. Every container and object name is portable, as
//! `omnia:blobstore` defines it.
//!
//! A row names each container `<scope>-<suffix>`, with suffixes of its own:
//!
//! - the store must start without any of them;
//! - a passing row deletes every container it created;
//! - a `scope` is a portable container name of at most 40 characters.
//!
//! A store that holds a deleted container's name for a while, as Azure Blob
//! Storage does, runs the rows again under a fresh `scope`.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::ops::Range;

use omnia_sdk::blobstore::container::Listing;
use omnia_sdk::blobstore::types::{self, Conflict, Etag, Precondition, Stored};
use omnia_sdk::blobstore::{self, Attributes, Container, ObjectMetadata, admin};
use omnia_sdk::{wit_future, wit_stream};

use super::{expect_code, is_code};

// a cursor still running after this many pages never ends
const MAX_PAGES: usize = 32;

// not UTF-8, so a provider that stores text cannot pass
const BINARY: &[u8] = &[0, 159, 146, 150, 255];

// the start of 2100 in milliseconds: a store that dates an object later
// dated it in a finer unit
const YEAR_2100: u64 = 4_102_444_800_000;

/// Runs every row of this module at once.
///
/// The rows share `scope` as the prefix of each container they create.
/// [This module](crate::contract::blob) says what a deployment must provide.
///
/// # Panics
///
/// Panics when the backend breaks a row's rule.
pub async fn all(scope: &str) {
    futures::join!(
        objects(scope),
        absent(scope),
        attributes(scope),
        delete_absent(scope),
        uncreated(scope),
        containers(scope),
        range(scope),
        listing(scope),
        copy_rename(scope),
        clear(scope),
        etags(scope),
        preconditions(scope),
    );
}

/// An object reads back as written, and a second
/// [`write`](Container::write) replaces all of it.
///
/// # Panics
///
/// Panics if an object reads back other bytes, keeps part of an earlier
/// write, or [`metadata`](Container::metadata) describes another object or
/// dates it after 2100.
pub async fn objects(scope: &str) {
    let container = create(scope, "objects").await;
    write(&container, "doc", BINARY).await;
    assert_eq!(read(&container, "doc").await, Some(BINARY.to_vec()), "a write changed bytes");

    write(&container, "doc", b"second").await;

    let stored = read(&container, "doc").await;
    assert_eq!(stored, Some(b"second".to_vec()), "a write kept part of the old object");
    let stored = metadata(&container, "doc").await.expect("the object is stored");
    let described = (stored.name.as_str(), stored.size);
    assert_eq!(described, ("doc", 6), "metadata described another object");
    assert!(stored.modified_at < YEAR_2100, "metadata dated the write after 2100");
    assert!(contains(&container, "doc").await, "a stored object is absent");
    remove(&container).await;
}

/// Every lookup of a missing object in a container that exists reads it as
/// absent.
///
/// # Panics
///
/// Panics if a lookup of a missing object fails or finds one.
pub async fn absent(scope: &str) {
    let container = create(scope, "absent").await;

    let get = container.read("missing").await;
    let range = container.read_range("missing", 0..1).await;
    let empty = container.read_range("missing", 0..0).await;
    let described = container.metadata("missing").await;
    let exists = container.contains("missing").await;

    assert_eq!(get.expect("read"), None, "read found a missing object");
    assert_eq!(range.expect("read_range"), None, "read_range found a missing object");
    assert_eq!(empty.expect("read_range"), None, "an empty range found a missing object");
    assert!(described.expect("metadata").is_none(), "metadata found a missing object");
    assert!(!exists.expect("contains"), "a missing object exists");
    remove(&container).await;
}

/// [`write_with`](Container::write_with) stores every attribute it is
/// given, or fails with the code `unsupported` and stores nothing.
///
/// # Panics
///
/// Panics if a write stores other attributes, or a refused write stores the
/// object.
pub async fn attributes(scope: &str) {
    let container = create(scope, "attributes").await;
    let attributes = Attributes {
        content_type: Some("text/plain".to_owned()),
        cache_control: Some("max-age=60".to_owned()),
        metadata: vec![("owner".to_owned(), "ann".to_owned())],
        ..Attributes::default()
    };

    let written = container.write_with("doc", b"x", &attributes).await;

    match written {
        Ok(()) => {
            let stored = metadata(&container, "doc").await.expect("the object is stored");
            let Attributes {
                content_type,
                cache_control,
                metadata,
                ..
            } = stored.attributes;
            let stored = (content_type, cache_control, metadata);
            let given = (attributes.content_type, attributes.cache_control, attributes.metadata);
            assert_eq!(stored, given, "a write stored other attributes");
        }
        Err(err) => {
            expect_code::<(), _>(Err(err), "unsupported", "write_with attributes");
            assert!(!contains(&container, "doc").await, "a refused write stored the object");
        }
    }
    remove(&container).await;
}

/// Deleting a missing object succeeds, and so does deleting one twice.
///
/// [`delete_many`](Container::delete_many) over a stored name and a missing
/// one deletes the stored object and leaves the rest.
///
/// # Panics
///
/// Panics if a delete fails, leaves its object behind, or deletes another.
pub async fn delete_absent(scope: &str) {
    let container = create(scope, "delete-absent").await;
    delete(&container, "missing").await;
    write(&container, "doomed", b"x").await;
    delete(&container, "doomed").await;
    delete(&container, "doomed").await;
    write(&container, "gone", b"x").await;
    write(&container, "kept", b"x").await;

    let deleted = container.delete_many(vec!["gone".to_owned(), "missing".to_owned()]).await;

    deleted.expect("delete_many with a missing name");
    assert_eq!(read(&container, "doomed").await, None, "a delete left the object");
    assert_eq!(read(&container, "gone").await, None, "delete_many left the object");
    let kept = read(&container, "kept").await;
    assert_eq!(kept, Some(b"x".to_vec()), "delete_many deleted another object");
    remove(&container).await;
}

/// A container nothing created fails with the code `not-found`, at
/// [`blobstore::open`] or at every call on the handle it opens, and creates
/// nothing.
///
/// The container then reads as absent, and deleting it succeeds.
///
/// # Panics
///
/// Panics if a call on the container succeeds, fails with another code, or
/// creates the container.
pub async fn uncreated(scope: &str) {
    let uncreated = scoped(scope, "uncreated");
    let source = create(scope, "uncreated-source").await;
    write(&source, "doc", b"x").await;

    match blobstore::open(&uncreated).await {
        Err(err) => expect_code::<(), _>(Err(err), "not-found", "open an uncreated container"),
        Ok(handle) => {
            let get = handle.read("doc").await;
            let range = handle.read_range("doc", 0..1).await;
            let put = handle.write("doc", b"x").await;
            let delete = handle.delete("doc".to_owned(), None).await;
            let stat = handle.stat("doc".to_owned()).await;
            let list = handle.list(String::new(), Listing::Flat, None, None).await;
            let exists = handle.exists("doc".to_owned()).await;
            let delete_many = handle.delete_many(vec!["doc".to_owned()]).await;
            let clear = handle.clear().await;
            let info = handle.info().await;
            let copy = source.copy("doc".to_owned(), &handle, "doc".to_owned(), None).await;

            expect_code(get, "not-found", "read on an uncreated container");
            expect_code(range, "not-found", "read_range on an uncreated container");
            expect_code(put, "not-found", "write on an uncreated container");
            expect_code(delete, "not-found", "delete on an uncreated container");
            expect_code(stat, "not-found", "stat on an uncreated container");
            expect_code(list, "not-found", "list on an uncreated container");
            expect_code(exists, "not-found", "exists on an uncreated container");
            expect_code(delete_many, "not-found", "delete_many on an uncreated container");
            expect_code(clear, "not-found", "clear on an uncreated container");
            expect_code(info, "not-found", "info on an uncreated container");
            expect_code(copy, "not-found", "copy into an uncreated container");
        }
    }

    assert!(!container_exists(&uncreated).await, "a call created the container");
    let deleted = admin::delete_container(uncreated).await;
    deleted.expect("delete an uncreated container");
    remove(&source).await;
}

/// Creating a container twice keeps its objects, and deleting it deletes
/// them with it.
///
/// [`info`](Container::info) names a created container, and deleting a
/// container twice succeeds.
///
/// # Panics
///
/// Panics if a second create empties the container, its metadata names
/// another, or a deleted container or its objects remain.
pub async fn containers(scope: &str) {
    let container = create(scope, "containers").await;
    write(&container, "doc", b"x").await;
    let again = blobstore::create(&container.name()).await;
    let again = again.expect("create the container again");

    let kept = read(&again, "doc").await;
    assert_eq!(kept, Some(b"x".to_vec()), "a second create emptied the container");
    assert!(container_exists(&container.name()).await, "a created container is absent");
    let info = container.info().await.expect("info");
    assert_eq!(info.name, container.name(), "the metadata names another container");

    admin::delete_container(container.name()).await.expect("delete the container");

    assert!(!container_exists(&container.name()).await, "a deleted container exists");
    match blobstore::open(&container.name()).await {
        Err(err) => expect_code::<(), _>(Err(err), "not-found", "open a deleted container"),
        Ok(handle) => expect_code(handle.read("doc").await, "not-found", "read a deleted one"),
    }
    let deleted = admin::delete_container(container.name()).await;
    deleted.expect("delete the container again");
}

/// [`read_range`](Container::read_range) reads a half-open range, clamped to
/// the object.
///
/// An empty range, an inverted one, and a range past the end read as empty
/// bytes.
///
/// # Panics
///
/// Panics if a range fails or reads back other bytes.
pub async fn range(scope: &str) {
    let container = create(scope, "range").await;
    write(&container, "digits", b"0123456789").await;

    #[expect(clippy::reversed_empty_ranges, reason = "an inverted range is a case")]
    let cases: [(Range<u64>, &[u8]); 7] = [
        (2..5, b"234"),
        (0..1, b"0"),
        (7..100, b"789"),
        (8..u64::MAX, b"89"),
        (4..4, b""),
        (6..3, b""),
        (20..30, b""),
    ];
    for (bounds, expected) in cases {
        let bytes = container.read_range("digits", bounds.clone()).await;
        let bytes = bytes.unwrap_or_else(|err| panic!("read_range {bounds:?}: {err}"));
        assert_eq!(bytes.as_deref(), Some(expected), "read_range {bounds:?} read other bytes");
    }
    remove(&container).await;
}

/// A [`Flat`](Listing::Flat) [`list`](Container::list) selects the objects
/// whose names start with a prefix, and its pages hold each one once.
///
/// # Panics
///
/// Panics if a listing fails or selects other objects, or its cursor repeats
/// a name, skips one, or never ends.
pub async fn listing(scope: &str) {
    let container = create(scope, "listing").await;
    for name in ["app/1", "app/2", "app/sub/3", "db/1"] {
        write(&container, name, b"x").await;
    }

    let cases: [(&str, &[&str]); 4] = [
        ("app/", &["app/1", "app/2", "app/sub/3"]),
        ("app/s", &["app/sub/3"]),
        ("", &["app/1", "app/2", "app/sub/3", "db/1"]),
        ("none/", &[]),
    ];
    for (prefix, expected) in cases {
        let names = walk(&container, prefix).await;
        assert_eq!(names, expected, "the prefix `{prefix}` selected other objects");
    }
    remove(&container).await;
}

/// [`copy`](Container::copy) duplicates an object, and
/// [`rename`](Container::rename) moves one, each replacing the destination.
///
/// A copy of a missing object fails with the code `not-found` and writes
/// nothing, and a rename onto itself keeps the object.
///
/// # Panics
///
/// Panics if a copy or a rename lands other bytes, a copy disturbs its
/// source, a rename keeps its source, or a refused copy writes.
pub async fn copy_rename(scope: &str) {
    let source = create(scope, "copy-source").await;
    let target = create(scope, "copy-target").await;
    write(&source, "doc", b"payload").await;
    write(&target, "old", b"old").await;
    let payload = Some(b"payload".to_vec());

    copy(&source, "doc", &target, "doc").await;
    copy(&source, "doc", &target, "old").await;
    assert_eq!(read(&target, "doc").await, payload, "a copy landed other bytes");
    assert_eq!(read(&target, "old").await, payload, "a copy kept the old object");
    assert_eq!(read(&source, "doc").await, payload, "a copy disturbed its source");

    let missing = source.copy("missing".to_owned(), &target, "lost".to_owned(), None).await;
    expect_code(missing, "not-found", "copy of a missing object");
    assert_eq!(read(&target, "lost").await, None, "a refused copy wrote");

    rename(&source, "doc", &source, "doc").await;
    rename(&target, "doc", &source, "moved").await;
    assert_eq!(read(&source, "doc").await, payload, "a rename onto itself lost the object");
    assert_eq!(read(&source, "moved").await, payload, "a rename landed other bytes");
    assert_eq!(read(&target, "doc").await, None, "a rename kept its source");
    remove(&source).await;
    remove(&target).await;
}

/// [`clear`](Container::clear) deletes every object and keeps the container.
///
/// # Panics
///
/// Panics if an object survives the clear, or the container does not.
pub async fn clear(scope: &str) {
    let container = create(scope, "clear").await;
    for name in ["a", "b/c"] {
        write(&container, name, b"x").await;
    }

    container.clear().await.expect("clear");

    assert!(walk(&container, "").await.is_empty(), "an object survived the clear");
    assert!(container_exists(&container.name()).await, "a clear deleted the container");
    remove(&container).await;
}

/// Every write of new bytes gives an object a new etag, even one that keeps its size.
///
/// The etag a [`put`](Container::put) returns is the one
/// [`stat`](Container::stat), [`get`](Container::get), and a
/// [`list`](Container::list) report for that state.
///
/// # Panics
///
/// Panics if two states of one size share an etag, or a call reports another
/// etag than the write returned.
pub async fn etags(scope: &str) {
    let container = create(scope, "etags").await;
    let mut etags = Vec::new();

    for data in [&b"one"[..], b"two", b"six"] {
        let etag = stored(&container, "doc", data).await;

        let stat = metadata(&container, "doc").await.map(|object| object.etag);
        assert_eq!(stat.as_ref(), Some(&etag), "stat reported another etag than the write");
        let read = read_etag(&container, "doc", data).await;
        assert_eq!(read, etag, "get reported another etag than the write");
        let listed = listed_etag(&container, "doc").await;
        assert_eq!(listed.as_ref(), Some(&etag), "a listing reported another etag than the write");
        etags.push(etag);
    }

    let distinct: BTreeSet<&Etag> = etags.iter().collect();
    assert_eq!(distinct.len(), 3, "two states of one size shared an etag: {etags:?}");
    remove(&container).await;
}

/// A write, delete, copy, or rename whose precondition fails changes nothing,
/// and answers a conflict holding the current etag or fails with the code
/// `unsupported`.
///
/// One whose precondition holds takes effect, or fails with the code
/// `unsupported` and changes nothing. A copy's or a rename's precondition
/// guards its destination, and each call may be refused on its own.
///
/// # Panics
///
/// Panics if a failed precondition takes effect, changes an object, or
/// reports another etag, or one that holds conflicts.
pub async fn preconditions(scope: &str) {
    let container = create(scope, "preconditions").await;
    let stale = stored(&container, "doc", b"old").await;
    let current = stored(&container, "doc", b"current").await;
    write(&container, "src", b"source").await;
    let unmatched = Precondition::Matches(stale.clone());
    let kept = Some(b"current".to_vec());

    // each failed precondition changes nothing
    let absent = put(&container, "doc", b"lost", Some(&Precondition::Absent)).await;
    conflicted(absent, &current, "a put that needs `doc` absent");
    assert_eq!(read(&container, "doc").await, kept, "a conflicting put changed `doc`");
    let put_stale = put(&container, "doc", b"lost", Some(&unmatched)).await;
    conflicted(put_stale, &current, "a put that needs a stale etag");
    assert_eq!(read(&container, "doc").await, kept, "a conflicting put changed `doc`");
    let delete_stale = container.delete("doc".to_owned(), Some(stale)).await;
    conflicted(delete_stale, &current, "a delete that needs a stale etag");
    assert_eq!(read(&container, "doc").await, kept, "a conflicting delete changed `doc`");
    let copy_stale = container
        .copy("src".to_owned(), &container, "doc".to_owned(), Some(unmatched.clone()))
        .await;
    conflicted(copy_stale, &current, "a copy that needs a stale etag");
    assert_eq!(read(&container, "doc").await, kept, "a conflicting copy changed `doc`");
    let rename_stale =
        container.rename("src".to_owned(), &container, "doc".to_owned(), Some(unmatched)).await;
    conflicted(rename_stale, &current, "a rename that needs a stale etag");
    assert_eq!(read(&container, "doc").await, kept, "a conflicting rename changed `doc`");
    let source = Some(b"source".to_vec());
    assert_eq!(read(&container, "src").await, source, "a conflicting rename moved its source");

    // a precondition that holds takes effect
    let created = put(&container, "new", b"new", Some(&Precondition::Absent)).await;
    let landed = took_effect(created, "a put onto an absent name").then(|| b"new".to_vec());
    assert_eq!(read(&container, "new").await, landed, "a put onto an absent name");

    let matching = Precondition::Matches(etag(&container, "doc").await);
    let updated = put(&container, "doc", b"updated", Some(&matching)).await;
    let mut expected = if took_effect(updated, "a put that needs the current etag") {
        b"updated".to_vec()
    } else {
        b"current".to_vec()
    };
    assert_eq!(read(&container, "doc").await, Some(expected.clone()), "a matching put");

    let matching = Precondition::Matches(etag(&container, "doc").await);
    let copied =
        container.copy("src".to_owned(), &container, "doc".to_owned(), Some(matching)).await;
    if took_effect(copied, "a copy that needs the current etag") {
        expected = b"source".to_vec();
    }
    assert_eq!(read(&container, "doc").await, Some(expected.clone()), "a matching copy");

    write(&container, "mover", b"moved").await;
    let matching = Precondition::Matches(etag(&container, "doc").await);
    let renamed =
        container.rename("mover".to_owned(), &container, "doc".to_owned(), Some(matching)).await;
    let renamed = took_effect(renamed, "a rename that needs the current etag");
    if renamed {
        expected = b"moved".to_vec();
    }
    assert_eq!(read(&container, "doc").await, Some(expected.clone()), "a matching rename");
    let stayed = (!renamed).then(|| b"moved".to_vec());
    assert_eq!(read(&container, "mover").await, stayed, "a matching rename and its source");

    let matching = etag(&container, "doc").await;
    let deleted = container.delete("doc".to_owned(), Some(matching)).await;
    let gone = took_effect(deleted, "a delete that needs the current etag");
    let left = (!gone).then_some(expected);
    assert_eq!(read(&container, "doc").await, left, "a matching delete");
    remove(&container).await;
}

fn scoped(scope: &str, suffix: &str) -> String {
    format!("{scope}-{suffix}")
}

async fn create(scope: &str, suffix: &str) -> Container {
    let name = scoped(scope, suffix);
    let created = blobstore::create(&name).await;
    created.unwrap_or_else(|err| panic!("create `{name}`: {err}"))
}

async fn write(container: &Container, name: &str, data: &[u8]) {
    let written = container.write(name, data).await;
    written.unwrap_or_else(|err| panic!("write `{name}` in `{}`: {err}", container.name()));
}

// a raw `put`, since `write` drops the etag the host stored
async fn put(
    container: &Container, name: &str, data: &[u8], when: Option<&Precondition>,
) -> Result<Result<Stored, Conflict>, types::Error> {
    let (mut writer, reader) = wit_stream::new();
    let (finish, finished) =
        wit_future::new(|| Err(types::Error::Other("the write was abandoned".to_owned())));
    let size = Some(data.len() as u64);
    let reply = container.put(name, size, reader, finished, &Attributes::default(), when);
    writer.write_all(data.to_vec()).await;
    drop(writer);
    drop(finish.write(Ok(())).await);
    reply.await
}

async fn stored(container: &Container, name: &str, data: &[u8]) -> Etag {
    let stored = put(container, name, data, None).await;
    let stored = stored.unwrap_or_else(|err| panic!("put `{name}`: {err}"));
    let stored = stored.unwrap_or_else(|conflict| {
        panic!("an unconditional put `{name}` conflicted: {conflict:?}")
    });
    stored.etag
}

async fn etag(container: &Container, name: &str) -> Etag {
    let stored = metadata(container, name).await;
    stored.unwrap_or_else(|| panic!("`{name}` is stored")).etag
}

// the etag `get` reports for `name`, whose bytes must be `data`
async fn read_etag(container: &Container, name: &str, data: &[u8]) -> Etag {
    let content = container.get(name.to_owned(), None).await;
    let content = content.unwrap_or_else(|err| panic!("get `{name}`: {err}"));
    let content = content.unwrap_or_else(|| panic!("`{name}` is stored"));
    let etag = content.metadata.etag.clone();
    let bytes = content.read().await.unwrap_or_else(|err| panic!("read `{name}`: {err}"));
    assert_eq!(&bytes[..], data, "get read another state of `{name}`");
    etag
}

// the etag of `name` in a flat listing of the names it prefixes
async fn listed_etag(container: &Container, name: &str) -> Option<Etag> {
    let mut after = None;
    for _ in 0..MAX_PAGES {
        let page = container.list(name.to_owned(), Listing::Flat, after, None).await;
        let page = page.unwrap_or_else(|err| panic!("list `{name}`: {err}"));
        if let Some(entry) = page.objects.into_iter().find(|entry| entry.name == name) {
            return Some(entry.etag);
        }
        after = Some(page.next?);
    }
    panic!("the cursor did not end within {MAX_PAGES} pages");
}

// a call whose precondition failed answers a conflict holding `current`, or
// is refused
#[track_caller]
fn conflicted<T: Debug>(
    outcome: Result<Result<T, Conflict>, types::Error>, current: &str, call: &str,
) {
    match outcome.map_err(omnia_sdk::Error::from) {
        Ok(Ok(stored)) => panic!("{call} took effect: {stored:?}"),
        Ok(Err(conflict)) => {
            assert_eq!(conflict.current.as_deref(), Some(current), "{call} reported another etag");
        }
        Err(err) => assert!(is_code(&err, "unsupported"), "{call} failed with `{err}`"),
    }
}

// whether a call whose precondition holds took effect, rather than being
// refused
#[track_caller]
fn took_effect<T>(outcome: Result<Result<T, Conflict>, types::Error>, call: &str) -> bool {
    match outcome.map_err(omnia_sdk::Error::from) {
        Ok(Ok(_)) => true,
        Ok(Err(conflict)) => panic!("{call} conflicted: {conflict:?}"),
        Err(err) => {
            assert!(is_code(&err, "unsupported"), "{call} failed with `{err}`");
            false
        }
    }
}

async fn read(container: &Container, name: &str) -> Option<Vec<u8>> {
    let read = container.read(name).await;
    let read = read.unwrap_or_else(|err| panic!("read `{name}` in `{}`: {err}", container.name()));
    read.map(Vec::from)
}

async fn metadata(container: &Container, name: &str) -> Option<ObjectMetadata> {
    let stored = container.metadata(name).await;
    stored.unwrap_or_else(|err| panic!("metadata of `{name}` in `{}`: {err}", container.name()))
}

async fn contains(container: &Container, name: &str) -> bool {
    let stored = container.contains(name).await;
    stored.unwrap_or_else(|err| panic!("contains `{name}` in `{}`: {err}", container.name()))
}

async fn delete(container: &Container, name: &str) {
    let deleted = container.remove(name).await;
    deleted.unwrap_or_else(|err| panic!("delete `{name}`: {err}"));
}

async fn copy(source: &Container, name: &str, dest: &Container, dest_name: &str) {
    let copied = source.copy(name.to_owned(), dest, dest_name.to_owned(), None).await;
    let copied = copied.unwrap_or_else(|err| panic!("copy `{name}` to `{dest_name}`: {err}"));
    copied.unwrap_or_else(|conflict| panic!("an unconditional copy conflicted: {conflict:?}"));
}

async fn rename(source: &Container, name: &str, dest: &Container, dest_name: &str) {
    let moved = source.rename(name.to_owned(), dest, dest_name.to_owned(), None).await;
    let moved = moved.unwrap_or_else(|err| panic!("rename `{name}` to `{dest_name}`: {err}"));
    moved.unwrap_or_else(|conflict| panic!("an unconditional rename conflicted: {conflict:?}"));
}

async fn container_exists(name: &str) -> bool {
    let exists = blobstore::exists(name).await;
    exists.unwrap_or_else(|err| panic!("exists `{name}`: {err}"))
}

async fn remove(container: &Container) {
    let name = container.name();
    let deleted = admin::delete_container(name.clone()).await;
    deleted.unwrap_or_else(|err| panic!("delete `{name}`: {err}"));
}

// the names `prefix` selects across every page its cursor reaches, sorted
async fn walk(container: &Container, prefix: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut after = None;
    for _ in 0..MAX_PAGES {
        let page = container.list(prefix.to_owned(), Listing::Flat, after, None).await;
        let page = page.unwrap_or_else(|err| panic!("list `{prefix}`: {err}"));
        names.extend(page.objects.into_iter().map(|object| object.name));
        after = page.next;
        if after.is_none() {
            names.sort();
            return names;
        }
    }
    panic!("the cursor did not end within {MAX_PAGES} pages");
}
