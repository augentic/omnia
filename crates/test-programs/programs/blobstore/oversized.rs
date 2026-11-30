//! Raw bindings: `put` over a backend that states a 64 KiB limit, in the
//! container the host creates.
//!
//! - A stream past its declared size, or past the limit with no size
//!   declared, is `invalid`, and the host stops reading it.
//! - A declared size past the limit is `invalid` before anything is read.
//! - A write of exactly the limit is stored.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::blobstore::container::Container;
use omnia_sdk::blobstore::store;
use omnia_sdk::blobstore::types::{Attributes, Conflict, Error, Stored};
use omnia_sdk::{wit_future, wit_stream};

omnia_sdk::command::export!(scenario);

const LIMIT: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;
const CHUNK: usize = 16 * 1024;

async fn scenario() {
    let objects = store::open("objects".to_owned()).await.expect("open the created container");

    // writes past their size or the limit
    for (name, size) in
        [("declared-ten", Some(10)), ("undeclared", None), ("declared-mib", Some(MIB))]
    {
        let (reply, unsent) = put(&objects, name, size, MIB).await;
        assert!(matches!(reply, Err(Error::Invalid(_))), "`{name}` answered {reply:?}");
        assert!(unsent > 0, "the host read all of `{name}`");
    }

    // a write of exactly the limit
    let (reply, unsent) = put(&objects, "exact", Some(LIMIT), LIMIT).await;
    reply.expect("put `exact`").expect("unconditional");
    assert_eq!(unsent, 0, "the host stopped reading `exact`");
}

// Stream `len` bytes as the object `name` from one reused chunk, then resolve
// `finished` with `ok`. Answers the reply and the bytes the host did not read.
async fn put(
    container: &Container, name: &str, size: Option<usize>, len: usize,
) -> (Result<Result<Stored, Conflict>, Error>, usize) {
    let (mut writer, reader) = wit_stream::new();
    let (finish, finished) = wit_future::new(|| Err(Error::Other("abandoned".to_owned())));
    let size = size.map(|size| size as u64);
    let reply = container.put(name, size, reader, finished, &plain(), None);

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

fn plain() -> Attributes {
    Attributes {
        content_type: None,
        content_encoding: None,
        content_language: None,
        content_disposition: None,
        cache_control: None,
        metadata: Vec::new(),
    }
}
