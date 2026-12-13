//! What a `container` handle answers over the in-memory default, behind a
//! backend that leaves each write pending after its first poll, mostly in the
//! container the host seeds.
//!
//! - A delimited listing folds each name below a `/` into a common prefix,
//!   and pages of one walk objects and prefixes in name order, even past a
//!   name that continues beyond U+10FFFF under a folded prefix.
//! - A range clamps to the object, and its `content` describes the whole
//!   object.
//! - Instants are milliseconds since the Unix epoch.
//! - A `put` whose `finished` is dropped answers the guest's own error, and
//!   one whose stream is shorter than its `size` is `invalid`.
//! - A precondition is checked, not refused. One that fails changes nothing
//!   and answers the current etag, and one that holds stores a new etag.
//! - Every call on a handle held across `delete-container` fails with
//!   `not-found`. Once the name is created again, the held handle reads an
//!   object written through the new one.
//! - The unstable `uploads` and `presign` interfaces link, and the default
//!   answers each call with `unsupported`.

#![cfg(target_arch = "wasm32")]

use std::fmt::Debug;

use omnia_sdk::blobstore::container::{ByteRange, Container, Content, Listing};
use omnia_sdk::blobstore::types::{
    Attributes, Conflict, Error, Etag, ObjectEntry, Precondition, Stored,
};
use omnia_sdk::blobstore::{admin, presign, store, uploads};
use omnia_sdk::{ErrorKind, wit_future, wit_stream};

omnia_sdk::command::export!(scenario);

// the starts of 2020 and of 2100, in milliseconds since the Unix epoch
const YEAR_2020_MS: u64 = 1_577_836_800_000;
const YEAR_2100_MS: u64 = 4_102_444_800_000;

// a listing still running after this many pages never ends
const MAX_PAGES: usize = 8;

async fn scenario() {
    let objects = store::open("objects".to_owned()).await.expect("open the seeded container");

    // writes that declare their size
    for (name, data) in [
        ("a/1", &b"a1"[..]),
        ("a/2", b"a2"),
        ("b", b"b"),
        ("c/d/e", b"cde"),
        ("c/x", b"cx"),
        ("digits", b"0123456789"),
    ] {
        let size = Some(data.len() as u64);
        let written = put(&objects, name, size, data.to_vec(), Some(Ok(())), None).await;
        written.unwrap_or_else(|err| panic!("put `{name}`: {err:?}")).expect("unconditional");
    }

    // a delimited listing folds deeper names into prefixes
    let top = objects.list(String::new(), Listing::Delimited, None, None).await.expect("list");
    assert_eq!(names(&top.objects), ["b", "digits"]);
    assert_eq!(top.common_prefixes, ["a/", "c/"]);
    let nested = objects.list("c/".to_owned(), Listing::Delimited, None, None).await;
    let nested = nested.expect("list");
    assert_eq!(names(&nested.objects), ["c/x"]);
    assert_eq!(nested.common_prefixes, ["c/d/"]);
    assert_eq!(walk(&objects, Listing::Delimited).await, ["a/", "b", "c/", "digits"]);
    past_highest_char().await;

    // a range clamps to the object
    for (range, expected) in [
        (ByteRange::Offset(7), &b"789"[..]),
        (ByteRange::Offset(20), b""),
        (ByteRange::Suffix(3), b"789"),
        (ByteRange::Suffix(20), b"0123456789"),
        (ByteRange::Span((2, 5)), b"234"),
        (ByteRange::Span((5, 2)), b""),
    ] {
        let shown = format!("{range:?}");
        let content = objects.get("digits".to_owned(), Some(range)).await.expect("get");
        let Content {
            metadata,
            data,
            finished,
        } = content.expect("a stored object");
        assert_eq!(metadata.size, 10, "{shown} describes the whole object");
        let bytes = data.collect().await;
        finished.await.expect("every selected byte arrives");
        assert_eq!(bytes, expected, "{shown}");
    }

    // instants are milliseconds
    let stat = objects.stat("digits".to_owned()).await.expect("stat").expect("a stored object");
    assert!((YEAR_2020_MS..YEAR_2100_MS).contains(&stat.modified_at), "{}", stat.modified_at);
    let info = objects.info().await.expect("info");
    let created = info.created_at.expect("the default records when it created a container");
    assert!((YEAR_2020_MS..YEAR_2100_MS).contains(&created), "{created}");

    // writes the guest abandons or cuts short
    let abandoned = put(&objects, "abandoned", None, b"abc".to_vec(), None, None).await;
    assert!(
        matches!(&abandoned, Err(Error::Other(detail)) if detail == "abandoned"),
        "{abandoned:?}"
    );
    let short = put(&objects, "short", Some(10), b"abc".to_vec(), Some(Ok(())), None).await;
    assert!(matches!(short, Err(Error::Invalid(_))), "{short:?}");

    // a precondition that fails changes nothing and answers the current etag
    let stale = stored(&objects, "guarded", b"old").await;
    let current = stored(&objects, "guarded", b"kept").await;
    stored(&objects, "source", b"source").await;
    let unmatched = Precondition::Matches(stale.clone());
    let absent = Precondition::Absent;
    let lost = || b"lost".to_vec();
    let put_absent = put(&objects, "guarded", None, lost(), Some(Ok(())), Some(&absent)).await;
    assert_eq!(found(put_absent), current, "a put that needs `guarded` absent");
    let put_stale = put(&objects, "guarded", None, lost(), Some(Ok(())), Some(&unmatched)).await;
    assert_eq!(found(put_stale), current, "a put that needs a stale etag");
    let delete_stale = objects.delete("guarded".to_owned(), Some(stale)).await;
    assert_eq!(found(delete_stale), current, "a delete that needs a stale etag");
    let copy_stale = objects
        .copy("source".to_owned(), &objects, "guarded".to_owned(), Some(unmatched.clone()))
        .await;
    assert_eq!(found(copy_stale), current, "a copy that needs a stale etag");
    let rename_stale =
        objects.rename("source".to_owned(), &objects, "guarded".to_owned(), Some(unmatched)).await;
    assert_eq!(found(rename_stale), current, "a rename that needs a stale etag");

    // a precondition that holds stores a new etag
    let created =
        put(&objects, "swapped", None, b"one".to_vec(), Some(Ok(())), Some(&absent)).await;
    let one = created.expect("put").expect("a put onto an absent name conflicted").etag;
    let matching = Precondition::Matches(one.clone());
    let updated = put(&objects, "swapped", None, b"two".to_vec(), Some(Ok(())), Some(&matching));
    let two = renewed(updated.await, &one, "a put that needs the current etag");
    stored(&objects, "copied", b"three").await;
    let matching = Some(Precondition::Matches(two.clone()));
    let copied = objects.copy("copied".to_owned(), &objects, "swapped".to_owned(), matching).await;
    let three = renewed(copied, &two, "a copy that needs the current etag");
    stored(&objects, "mover", b"four").await;
    let matching = Some(Precondition::Matches(three.clone()));
    let renamed = objects.rename("mover".to_owned(), &objects, "swapped".to_owned(), matching);
    let four = renewed(renamed.await, &three, "a rename that needs the current etag");
    let deleted = objects.delete("swapped".to_owned(), Some(four)).await;
    assert!(matches!(deleted, Ok(Ok(()))), "a delete that needs the current etag: {deleted:?}");

    held_across_delete().await;
    unstable(&objects).await;
}

// Pages of one past names under `a/` that extend `a/\u{10ffff}`, the bound
// the host resumes a folded `a/` from, so they sort after it.
async fn past_highest_char() {
    let container = admin::create_container("past".to_owned()).await.expect("create");
    for name in ["a/\u{10ffff}x", "a/\u{10ffff}y", "b"] {
        container.write(name, b"x").await.unwrap_or_else(|err| panic!("write `{name}`: {err:?}"));
    }
    assert_eq!(walk(&container, Listing::Delimited).await, ["a/", "b"]);
    let flat = walk(&container, Listing::Flat).await;
    assert_eq!(flat, ["a/\u{10ffff}x", "a/\u{10ffff}y", "b"]);
}

// a handle held across `delete-container`, and the name created again
async fn held_across_delete() {
    let name = "deleted".to_owned();
    let container = admin::create_container(name.clone()).await.expect("create the container");
    container.write("doc", b"old").await.expect("write an object");
    let source = admin::create_container("source".to_owned()).await.expect("create the source");
    source.write("doc", b"x").await.expect("write the source object");

    admin::delete_container(name.clone()).await.expect("delete the container");

    not_found(container.read("doc").await, "read on a deleted container");
    not_found(container.read_range("doc", 0..1).await, "read_range on a deleted container");
    not_found(container.write("doc", b"x").await, "write on a deleted container");
    not_found(container.delete("doc".to_owned(), None).await, "delete on a deleted container");
    not_found(container.stat("doc".to_owned()).await, "stat on a deleted container");
    let list = container.list(String::new(), Listing::Flat, None, None).await;
    not_found(list, "list on a deleted container");
    not_found(container.exists("doc".to_owned()).await, "exists on a deleted container");
    let delete_many = container.delete_many(vec!["doc".to_owned()]).await;
    not_found(delete_many, "delete_many on a deleted container");
    not_found(container.clear().await, "clear on a deleted container");
    not_found(container.info().await, "info on a deleted container");
    let copy = source.copy("doc".to_owned(), &container, "doc".to_owned(), None).await;
    not_found(copy, "copy into a deleted container");

    let again = admin::create_container(name).await.expect("create the container again");
    again.write("doc", b"new").await.expect("write through the new handle");
    let read = container.read("doc").await.expect("read through the held handle");
    assert_eq!(read.as_deref(), Some(&b"new"[..]), "the held handle read other bytes");
}

// the unstable interfaces, which the default does not serve
async fn unstable(objects: &Container) {
    let begun = uploads::begin(objects, "big".to_owned(), Attributes::default()).await;
    unsupported(begun.err(), "no multipart uploads");
    let resumed = uploads::resume(objects, "upload-1".to_owned()).await;
    unsupported(resumed.err(), "no multipart uploads");

    let read = presign::read(objects, "big".to_owned(), 60_000).await;
    unsupported(read.err(), "no presigned requests");
    let written =
        presign::write(objects, "big".to_owned(), Attributes::default(), None, 60_000).await;
    unsupported(written.err(), "no presigned requests");
}

// Write `data` as the object `name`, guarded by `when`, then resolve
// `finished` with `verdict`, or drop it unresolved when there is none.
async fn put(
    container: &Container, name: &str, size: Option<u64>, data: Vec<u8>,
    verdict: Option<Result<(), Error>>, when: Option<&Precondition>,
) -> Result<Result<Stored, Conflict>, Error> {
    let (mut writer, reader) = wit_stream::new();
    let (finish, finished) = wit_future::new(|| Err(Error::Other("abandoned".to_owned())));
    let reply = container.put(name, size, reader, finished, &Attributes::default(), when);
    writer.write_all(data).await;
    drop(writer);
    match verdict {
        Some(verdict) => drop(finish.write(verdict).await),
        None => drop(finish),
    }
    reply.await
}

async fn stored(container: &Container, name: &str, data: &[u8]) -> Etag {
    let written = put(container, name, None, data.to_vec(), Some(Ok(())), None).await;
    written.unwrap_or_else(|err| panic!("put `{name}`: {err:?}")).expect("unconditional").etag
}

// the current etag a call whose precondition failed answers
#[track_caller]
fn found<T: Debug>(outcome: Result<Result<T, Conflict>, Error>) -> Etag {
    match outcome {
        Ok(Err(Conflict {
            current: Some(current),
        })) => current,
        other => panic!("a failed precondition answered {other:?}"),
    }
}

// the etag a call whose precondition held stored, which replaced `previous`
#[track_caller]
fn renewed(outcome: Result<Result<Stored, Conflict>, Error>, previous: &str, call: &str) -> Etag {
    let stored = outcome.unwrap_or_else(|err| panic!("{call}: {err:?}"));
    let stored = stored.unwrap_or_else(|conflict| panic!("{call} conflicted: {conflict:?}"));
    assert_ne!(stored.etag, previous, "{call} kept the etag");
    stored.etag
}

// the names and prefixes pages of one hold, in the order they hold them
async fn walk(container: &Container, listing: Listing) -> Vec<String> {
    let (mut walked, mut after) = (Vec::new(), None);
    for _ in 0..MAX_PAGES {
        let page = container.list(String::new(), listing, after, Some(1)).await;
        let page = page.expect("list");
        assert_eq!(page.objects.len() + page.common_prefixes.len(), 1, "a page of one");
        walked.extend(names(&page.objects));
        walked.extend(page.common_prefixes);
        match page.next {
            Some(next) => after = Some(next),
            None => return walked,
        }
    }
    panic!("the listing did not end within {MAX_PAGES} pages");
}

fn names(objects: &[ObjectEntry]) -> Vec<String> {
    objects.iter().map(|object| object.name.clone()).collect()
}

#[track_caller]
fn not_found<T: Debug, E: Into<omnia_sdk::Error>>(result: Result<T, E>, call: &str) {
    match result.map_err(Into::into) {
        Ok(value) => panic!("{call} returned {value:?}, not a `not-found` failure"),
        Err(err) => assert!(
            err.kind() == ErrorKind::ServerError && err.code() == "not-found",
            "{call} failed with `{err}`, not `not-found`"
        ),
    }
}

#[track_caller]
fn unsupported(error: Option<Error>, needle: &str) {
    assert!(
        matches!(&error, Some(Error::Unsupported(detail)) if detail.contains(needle)),
        "expected `unsupported` holding {needle:?}, got {error:?}"
    );
}
