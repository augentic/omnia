//! The `omnia:docstore` rows.
//!
//! Each row opens a collection of its own, so the rows run in any order, or
//! all at once, over one store. Every collection name, id, body, and field
//! the rows use is portable, as the
//! [document store reference](https://github.com/augentic/omnia/blob/main/docs/reference/docstore.md#portable-names-and-bodies)
//! defines it. The store must declare the rows' collections, `insertexists`,
//! `portablequery`, `filterlimits`, and `optionalquery`, and start with them
//! empty. It must leave [`UNDECLARED`] undeclared.

use std::iter;

use omnia_sdk::Result;
use omnia_sdk::docstore::{self, Collection, Exists, Filter, Query, ScalarValue, SortField};
use serde_json::{Value, json};

use super::{expect_code, is_code};

/// A collection the deployment does not declare.
pub const UNDECLARED: &str = "undeclared";

const EXISTS: &str = "insertexists";
const PORTABLE: &str = "portablequery";
const LIMITS: &str = "filterlimits";
const OPTIONAL: &str = "optionalquery";

// a cursor still running after this many pages never ends
const MAX_PAGES: usize = 32;

/// Runs every row of this module at once.
///
/// [This module](crate::contract::document) says what a deployment must provide.
///
/// # Panics
///
/// Panics when the backend breaks a row's rule.
pub async fn all() {
    futures::join!(
        insert_exists(),
        portable_query(),
        filter_limits(),
        optional_query(),
        undeclared()
    );
}

/// [`insert`](Collection::insert) on an id already stored returns [`Exists`]
/// and leaves the stored document unchanged.
///
/// [`read`](Collection::read) and [`contains`](Collection::contains) find
/// the stored id, and no other.
///
/// # Panics
///
/// Panics if the second insert fails, succeeds, or replaces the body, or a
/// lookup finds another document.
pub async fn insert_exists() {
    let collection = open(EXISTS).await;
    let first = collection.insert("dup", &json!({"v": 1})).await;
    assert_eq!(first.expect("insert a fresh id"), Ok(()), "a fresh id was refused");

    let second = collection.insert("dup", &json!({"v": 2})).await;

    assert_eq!(second.expect("insert a stored id"), Err(Exists));
    let stored = collection.get_json::<Value>("dup").await.expect("get_json");
    assert_eq!(stored, Some(json!({"v": 1})), "a refused insert replaced the body");
    let raw = collection.read("dup").await.expect("read").expect("the document is stored");
    assert_eq!(raw.id, "dup", "read returned another document");
    assert!(collection.read("missing").await.expect("read").is_none(), "read found a missing id");
    let contains = collection.contains("dup").await.expect("contains");
    let missing = collection.contains("missing").await.expect("contains");
    assert_eq!((contains, missing), (true, false), "contains found other ids");
}

/// Every portable filter selects what [`Filter::matches`] selects, a small
/// `limit` pages through each match once, as
/// [`find_all`](Collection::find_all) does, and a zero `limit` fails with
/// the code `invalid`.
///
/// # Panics
///
/// Panics if a filter selects other documents, a page holds more than its
/// `limit`, the cursor repeats or skips a match, or a zero `limit` does not
/// fail with the code `invalid`.
pub async fn portable_query() {
    let collection = open(PORTABLE).await;
    let stored = [
        ("a", json!({"kind": "fruit", "rank": 3, "weight": 0.5, "fresh": true})),
        ("b", json!({"kind": "veg", "rank": 1, "weight": 2.5, "fresh": false})),
        ("c", json!({"kind": "fruit", "rank": 2, "weight": 1.0, "fresh": false})),
        ("d", json!({"kind": "grain", "rank": 5, "weight": 4.0, "fresh": true})),
        ("e", json!({"kind": "veg", "rank": 4, "weight": 1.5, "fresh": true})),
    ];
    seed(&collection, &stored).await;

    for filter in [
        Filter::eq("kind", "fruit"),
        Filter::ne("kind", "fruit"),
        Filter::gt("rank", 2),
        Filter::gte("weight", 1.5),
        Filter::lt("rank", 3),
        Filter::lte("weight", 1.0),
        Filter::eq("fresh", true),
        Filter::in_list("kind", ["veg", "grain"]),
        Filter::not_in_list("rank", [1, 5]),
        Filter::and([Filter::eq("fresh", true), Filter::gt("rank", 3)]),
        Filter::or([Filter::eq("kind", "grain"), Filter::lt("weight", 1.0)]),
        !Filter::eq("kind", "veg"),
        Filter::or([
            Filter::and([Filter::eq("kind", "fruit"), Filter::gt("rank", 2)]),
            Filter::and([Filter::eq("kind", "veg"), Filter::lt("weight", 2.0)]),
        ]),
        !Filter::or([Filter::eq("kind", "veg"), Filter::gt("rank", 4)]),
        !Filter::and([Filter::eq("fresh", true), Filter::lt("rank", 4)]),
    ] {
        let selected = walk(&collection, &filtered(&filter)).await;
        let selected = selected.unwrap_or_else(|err| panic!("{filter:?} failed with `{err}`"));
        assert_eq!(sorted(selected), matching(&stored, &filter), "{filter:?} selected others");
    }

    let paged = Query::builder().filter(Filter::gte("rank", 2)).limit(2).build();
    let walked = walk(&collection, &paged).await.expect("page through the matches");
    let expected = matching(&stored, &Filter::gte("rank", 2));
    assert_eq!(sorted(walked), expected, "the pages did not hold each match once");
    let found = collection.find_all(&paged).await.expect("find_all");
    let found = found.into_iter().map(|document| document.id).collect();
    assert_eq!(sorted(found), expected, "find_all did not hold each match once");

    let zero = Query::builder().limit(0).build();
    expect_code(collection.find(&zero).await, "invalid", "a query with a zero limit");
}

/// A filter past a limit [`Filter::check`] enforces fails the query with the
/// code `invalid`.
///
/// The row queries with each of these filters:
///
/// - one nested a level deeper than [`Filter::MAX_DEPTH`];
/// - a list one value longer than [`Filter::MAX_LIST_LEN`];
/// - an empty list;
/// - an empty `and`, and an empty `or`;
/// - one condition more than [`Filter::MAX_CONDITIONS`];
/// - a number that is not finite;
/// - an ordering comparison with `null`, and one with a boolean.
///
/// # Panics
///
/// Panics if a query with one of those filters is served, or fails with
/// another code.
pub async fn filter_limits() {
    let collection = open(LIMITS).await;
    let deep = (0..Filter::MAX_DEPTH).fold(Filter::eq("rank", 1), |inner, _| !inner);
    let long = Filter::in_list("rank", iter::repeat_n(1, Filter::MAX_LIST_LEN + 1));
    let many = Filter::and(iter::repeat_n(Filter::eq("rank", 1), Filter::MAX_CONDITIONS + 1));

    for (filter, refused) in [
        (deep, "a filter nested past the depth limit"),
        (long, "a list past the length limit"),
        (Filter::not_in_list("rank", Vec::<i32>::new()), "an empty list"),
        (Filter::and([]), "an empty `and`"),
        (Filter::or([]), "an empty `or`"),
        (many, "a filter past the condition limit"),
        (Filter::gt("rank", f64::NAN), "a number that is not finite"),
        (Filter::gt("rank", ScalarValue::Null), "an ordering comparison with `null`"),
        (Filter::lt("rank", true), "an ordering comparison with a boolean"),
    ] {
        expect_code(collection.find(&filtered(&filter)).await, "invalid", refused);
    }
}

/// Each optional query feature returns what [`Filter::matches`] and
/// [`SortField::compare`] define, or fails with the code `unsupported`.
///
/// The optional features are:
///
/// - the string predicates;
/// - the null predicates, a comparison with `null`, and a list that holds
///   `null`;
/// - a dotted field path;
/// - an array test;
/// - `order_by`.
///
/// # Panics
///
/// Panics if a feature selects or orders other documents, or fails with
/// another code.
pub async fn optional_query() {
    let collection = open(OPTIONAL).await;
    let stored = [
        ("a", json!({"name": "apple", "rank": 3, "tag": "x", "tags": ["x"], "meta": {"level": 1}})),
        ("b", json!({"name": "banana", "rank": 1, "tag": null, "tags": [], "meta": {"level": 2}})),
        ("c", json!({"name": "cherry", "rank": 2, "tags": "x", "meta": {"level": 1}})),
        (
            "d",
            json!({"name": "date", "rank": 2, "tag": "y", "tags": ["y", "x"], "meta": {"level": 3}}),
        ),
    ];
    seed(&collection, &stored).await;

    for filter in [
        Filter::contains("name", "an"),
        Filter::starts_with("name", "ch"),
        Filter::ends_with("name", "e"),
        Filter::is_null("tag"),
        Filter::is_not_null("tag"),
        Filter::eq("tag", ScalarValue::Null),
        Filter::ne("tag", ScalarValue::Null),
        Filter::in_list("tag", [ScalarValue::Null, ScalarValue::from("x")]),
        Filter::eq("meta.level", 1),
        Filter::array_contains("tags", "x"),
    ] {
        let selected = walk(&collection, &filtered(&filter)).await.map(sorted);
        served(selected, &matching(&stored, &filter), &format!("{filter:?}"));
    }

    for sort in [SortField::asc("rank"), SortField::desc("rank")] {
        let mut expected: Vec<_> = stored.iter().collect();
        expected.sort_by(|(a_id, a), (b_id, b)| sort.compare(a, b).then_with(|| a_id.cmp(b_id)));
        let expected: Vec<String> = expected.into_iter().map(|(id, _)| (*id).to_owned()).collect();
        let query = Query::builder().order_by(vec![sort.clone()]).build();
        served(walk(&collection, &query).await, &expected, &format!("{sort:?}"));
    }
}

/// Opening a collection the deployment does not declare, or the first call
/// on it, fails with the code `not-found`.
///
/// # Panics
///
/// Panics if [`UNDECLARED`] opens and a call on it succeeds, or either fails
/// with another code.
pub async fn undeclared() {
    match docstore::open(UNDECLARED).await {
        Err(err) => expect_code::<(), _>(Err(err), "not-found", "opening an undeclared collection"),
        Ok(collection) => {
            let read = collection.read("doc").await;
            let contains = collection.contains("doc").await;
            let inserted = collection.insert("doc", &json!({})).await;
            let upserted = collection.upsert("doc", &json!({})).await;
            let removed = collection.remove("doc").await;
            let found = collection.find(&Query::default()).await;

            expect_code(read, "not-found", "read on an undeclared collection");
            expect_code(contains, "not-found", "contains on an undeclared collection");
            expect_code(inserted, "not-found", "insert on an undeclared collection");
            expect_code(upserted, "not-found", "upsert on an undeclared collection");
            expect_code(removed, "not-found", "remove on an undeclared collection");
            expect_code(found, "not-found", "find on an undeclared collection");
        }
    }
}

// an optional feature is served as the reference defines it, or refused
#[track_caller]
fn served(selected: Result<Vec<String>>, expected: &[String], feature: &str) {
    match selected {
        Ok(ids) => assert_eq!(ids, expected, "{feature} returned other documents"),
        Err(err) => assert!(is_code(&err, "unsupported"), "{feature} failed with `{err}`"),
    }
}

async fn open(name: &str) -> Collection {
    docstore::open(name).await.unwrap_or_else(|err| panic!("open `{name}`: {err}"))
}

async fn seed(collection: &Collection, stored: &[(&str, Value)]) {
    for (id, body) in stored {
        collection.upsert(id, body).await.unwrap_or_else(|err| panic!("upsert {id}: {err}"));
    }
}

// the ids `query` selects, page by page, in the order the pages hold them
async fn walk(collection: &Collection, query: &Query) -> Result<Vec<String>> {
    let mut query = query.clone();
    let mut ids = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = collection.find(&query).await?;
        if let Some(limit) = query.limit {
            let held = u32::try_from(page.documents.len()).unwrap_or(u32::MAX);
            assert!(held <= limit, "a page held {held} documents over a limit of {limit}");
        }
        ids.extend(page.documents.into_iter().map(|document| document.id));
        match page.next {
            Some(next) => query.after = Some(next),
            None => return Ok(ids),
        }
    }
    panic!("the cursor did not end within {MAX_PAGES} pages");
}

// `stored` lists its documents in id order, so the ids come back sorted
fn matching(stored: &[(&str, Value)], filter: &Filter) -> Vec<String> {
    stored.iter().filter(|(_, body)| filter.matches(body)).map(|(id, _)| (*id).to_owned()).collect()
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

fn filtered(filter: &Filter) -> Query {
    Query::builder().filter(filter.clone()).build()
}
