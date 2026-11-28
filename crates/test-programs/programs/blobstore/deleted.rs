//! A handle held across `delete-container`.
//!
//! Every call the `uncreated` row makes fails with `not-found`. Creating
//! the name again, the same handle reads an object written through the new
//! one.

#![cfg(target_arch = "wasm32")]

use std::fmt::Debug;

use omnia_sdk::blobstore::admin;
use omnia_sdk::blobstore::container::Listing;
use omnia_sdk::{Error, ErrorKind};

omnia_sdk::command::export!(scenario);

async fn scenario() {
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

#[track_caller]
fn not_found<T: Debug, E: Into<Error>>(result: Result<T, E>, call: &str) {
    match result.map_err(Into::into) {
        Ok(value) => panic!("{call} returned {value:?}, not a `not-found` failure"),
        Err(err) => assert!(
            err.kind() == ErrorKind::ServerError && err.code() == "not-found",
            "{call} failed with `{err}`, not `not-found`"
        ),
    }
}
