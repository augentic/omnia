//! Over a backend that states a 64 KiB limit, in the container the host seeds
//! with a 1 MiB object:
//!
//! - A `put` stream past its declared size, or past the limit with no size
//!   declared, is `invalid`, and the host stops reading it.
//! - A `put` declared past the limit is `invalid` before anything is read, and
//!   one of exactly the limit is stored.
//! - Reading the seeded 1 MiB object whole, or a range of 64 KiB plus one
//!   byte, is `invalid`, while a range of 64 KiB returns those bytes.
//! - A range is held to the limit once clamped to the object, so a span
//!   that runs past the end selects only the bytes before it.
//! - Copying or renaming the 1 MiB object is `invalid`.

use bytes::Bytes;
use omnia_sdk::blobstore::container::{ByteRange, Container};
use omnia_sdk::blobstore::store;
use omnia_sdk::blobstore::types::{Attributes, Conflict, Error, Stored};
use omnia_sdk::{ErrorKind, wit_future, wit_stream};

omnia_sdk::command::export!(scenario);

const LIMIT: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;
const CHUNK: usize = 16 * 1024;
const OFFSET: usize = 100;

async fn scenario() {
    let objects = store::open("objects".to_owned()).await.expect("open the created container");

    // writes past their size or the limit
    for (name, size) in
        [("declared-ten", Some(10)), ("undeclared", None), ("declared-mib", Some(MIB))]
    {
        let (reply, unsent) = put(&objects, name, size, MIB).await;
        invalid(reply, name);
        assert!(unsent > 0, "the host read all of `{name}`");
    }

    // a write of exactly the limit
    let (reply, unsent) = put(&objects, "exact", Some(LIMIT), LIMIT).await;
    reply.expect("put `exact`").expect("unconditional");
    assert_eq!(unsent, 0, "the host stopped reading `exact`");

    // reads, copies, and renames of an object larger than the limit
    invalid(objects.read("big").await, "read `big` whole");
    let over = OFFSET as u64..(OFFSET + LIMIT + 1) as u64;
    invalid(objects.read_range("big", over).await, "read 64 KiB + 1 of `big`");

    let within = OFFSET as u64..(OFFSET + LIMIT) as u64;
    let slice = objects
        .read_range("big", within)
        .await
        .expect("read 64 KiB of `big`")
        .expect("`big` exists");
    assert_eq!(slice, pattern(OFFSET, LIMIT), "64 KiB range of `big`");

    // ranges clamped to the object before the limit applies
    let past_end = ByteRange::Span(((MIB - 10) as u64, (MIB + LIMIT) as u64));
    let tail = get(&objects, past_end).await.expect("a span past the end of `big`");
    assert_eq!(tail, pattern(MIB - 10, 10), "a span past the end of `big`");
    let offset = get(&objects, ByteRange::Offset((MIB - LIMIT) as u64)).await;
    assert_eq!(offset.expect("an offset of 64 KiB"), pattern(MIB - LIMIT, LIMIT));
    let over = ByteRange::Offset((MIB - LIMIT - 1) as u64);
    invalid(get(&objects, over).await, "an offset of 64 KiB + 1");
    let over = ByteRange::Suffix((LIMIT + 1) as u64);
    invalid(get(&objects, over).await, "a suffix of 64 KiB + 1");

    let copied = objects.copy("big".to_owned(), &objects, "copied".to_owned(), None).await;
    invalid(copied, "copy `big`");
    let renamed = objects.rename("big".to_owned(), &objects, "renamed".to_owned(), None).await;
    invalid(renamed, "rename `big`");

    // an object that grows between `object_info` and `get_data` is neither cut
    // short nor allowed past the limit
    let grown = objects.read("grown").await.expect("read `grown`").expect("`grown` exists");
    assert_eq!(grown.as_ref(), &[b'x'; 100][..], "`grown` was cut short");
    invalid(objects.read("grown-over").await, "read `grown-over`");
}

// The bytes `range` selects in `big`, through the raw `get`.
async fn get(container: &Container, range: ByteRange) -> omnia_sdk::Result<Bytes> {
    let content = container.get("big".to_owned(), Some(range)).await?;
    content.expect("`big` exists").read().await
}

// `len` bytes of the host's pattern for `big` from `start`. Its period is
// prime, so the bytes at any offset are its own.
fn pattern(start: usize, len: usize) -> Vec<u8> {
    (0..251).cycle().skip(start).take(len).collect()
}

#[track_caller]
fn invalid<T, E: Into<omnia_sdk::Error>>(result: Result<T, E>, call: &str) {
    match result.map_err(Into::into) {
        Ok(_) => panic!("{call} succeeded instead of failing as `invalid`"),
        Err(err) => assert!(
            err.kind() == ErrorKind::ServerError && err.code() == "invalid",
            "{call} failed with `{err}`, not `invalid`"
        ),
    }
}

// Stream `len` bytes as the object `name` from one reused chunk, then resolve
// `finished` with `ok`. Answers the reply and the bytes the host did not read.
async fn put(
    container: &Container, name: &str, size: Option<usize>, len: usize,
) -> (Result<Result<Stored, Conflict>, Error>, usize) {
    let (mut writer, reader) = wit_stream::new();
    let (finish, finished) = wit_future::new(|| Err(Error::Other("abandoned".to_owned())));
    let size = size.map(|size| size as u64);
    let reply = container.put(name, size, reader, finished, &Attributes::default(), None);

    let mut chunk = Vec::with_capacity(CHUNK);
    let mut sent = 0;
    while sent < len {
        let piece = CHUNK.min(len - sent);
        chunk.resize(piece, 0);
        chunk = writer.write_all(chunk).await;
        if !chunk.is_empty() {
            break;
        }
        sent += piece;
    }
    drop(writer);
    drop(finish.write(Ok(())).await);
    (reply.await, len - sent)
}
