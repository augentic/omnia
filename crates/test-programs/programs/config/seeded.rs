//! Config reads and listings answer from the host's seeded map and nothing
//! else, and `#[derive(Settings)]` loads through those reads.
//!
//! - A seeded key resolves, a credential among them too, an empty value is
//!   still set, and a variable every test process carries in its environment
//!   reads as unset.
//! - A listing returns exactly the seeded entries, and pages a prefix one
//!   entry at a time.
//! - A struct loads every field from its key, and an `Option` field loads as
//!   `None` when its key is unset. An unset key fails with the code
//!   `not-found`, and a value that does not parse with `invalid`.

#![cfg(target_arch = "wasm32")]

use std::fmt::Debug;

use omnia_sdk::config::{self, entries};
use omnia_sdk::sql::{Field, FromRow, Row};
use omnia_sdk::{ErrorKind, Result, Settings};

omnia_sdk::command::export!(scenario);

// a prefix still paging after this many pages never ends
const MAX_PAGES: usize = 8;

#[derive(Debug, Settings)]
#[setting(prefix = "ORDERS_")]
struct Orders {
    region: String,
    r#type: String,
    #[setting(key = "RETRIES")]
    retries: u8,
    currency: Option<String>,
    discount: Option<u8>,
}

#[derive(Debug, Settings)]
#[expect(dead_code, reason = "it only ever fails to load")]
struct Unset {
    missing: String,
}

#[derive(Debug, Settings)]
#[expect(dead_code, reason = "it only ever fails to load")]
struct Mistyped {
    #[setting(key = "ORDERS_REGION")]
    region: u16,
}

#[derive(FromRow)]
struct Record {
    r#type: String,
}

async fn scenario() {
    // reads
    let greeting = config::parse::<String>("GREETING").await.expect("seeded key");
    assert_eq!(greeting.as_deref(), Some("hello"));
    let key = config::parse::<String>("API_KEY").await.expect("seeded key");
    assert_eq!(key.as_deref(), Some("config-secret-marker"));
    let empty = config::parse::<String>("EMPTY").await.expect("seeded key");
    assert_eq!(empty.as_deref(), Some(""), "an empty value is set");
    let path = config::parse::<String>("PATH").await.expect("an unset key is not an error");
    assert_eq!(path, None, "the process environment does not leak");

    // a full listing
    let all = entries::list(String::new(), None, None).await.expect("list every entry");
    assert_eq!(all.next, None, "one page holds every entry");
    assert_eq!(
        sorted(all.entries),
        pairs(&[
            ("API_KEY", "config-secret-marker"),
            ("EMPTY", ""),
            ("GREETING", "hello"),
            ("ORDERS_CURRENCY", "nzd"),
            ("ORDERS_REGION", "eu"),
            ("ORDERS_TYPE", "order"),
            ("RETRIES", "3"),
        ])
    );

    // a prefix, one entry a page
    let orders = [("ORDERS_CURRENCY", "nzd"), ("ORDERS_REGION", "eu"), ("ORDERS_TYPE", "order")];
    assert_eq!(sorted(walk("ORDERS_").await), pairs(&orders));

    // a prefix that matches no key
    let none = entries::list("MISSING_".to_owned(), None, None).await.expect("an empty listing");
    assert!(none.entries.is_empty(), "no key starts with the prefix");
    assert_eq!(none.next, None);

    // a struct loads each field from its key, and an unset optional one as `None`
    assert_eq!(
        Orders::KEYS,
        ["ORDERS_REGION", "ORDERS_TYPE", "RETRIES", "ORDERS_CURRENCY", "ORDERS_DISCOUNT"]
    );
    let orders = Orders::load().await.expect("every required key is seeded");
    assert_eq!((orders.region.as_str(), orders.retries), ("eu", 3));
    assert_eq!(orders.r#type, "order");
    assert_eq!((orders.currency.as_deref(), orders.discount), (Some("nzd"), None));
    expect_code(Unset::load().await, "not-found");
    expect_code(Mistyped::load().await, "invalid");

    // the typed reads it loads through
    assert_eq!(config::parse::<u8>("RETRIES").await.expect("a seeded key"), Some(3));
    assert_eq!(config::parse::<u8>("MISSING").await.expect("an unset key"), None);
    expect_code(config::require::<u8>("MISSING").await, "not-found");
    expect_code(config::parse::<u8>("ORDERS_REGION").await, "invalid");

    // a raw identifier reads its plain column name
    let row = Row {
        fields: vec![Field {
            name: "type".to_owned(),
            value: "order".into(),
        }],
    };
    let record = Record::from_row(&row).expect("the plain column name is present");
    assert_eq!(record.r#type, "order");
}

// every entry under `prefix`, one a page
async fn walk(prefix: &str) -> Vec<(String, String)> {
    let (mut walked, mut after) = (Vec::new(), None);
    for _ in 0..MAX_PAGES {
        let page = entries::list(prefix.to_owned(), after, Some(1)).await.expect("a page");
        assert_eq!(page.entries.len(), 1, "a page of one");
        walked.extend(page.entries);
        match page.next {
            Some(next) => after = Some(next),
            None => return walked,
        }
    }
    panic!("the listing did not end within {MAX_PAGES} pages");
}

fn sorted(mut entries: Vec<(String, String)>) -> Vec<(String, String)> {
    entries.sort_unstable();
    entries
}

fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries.iter().map(|&(key, value)| (key.to_owned(), value.to_owned())).collect()
}

fn expect_code<T: Debug>(result: Result<T>, code: &str) {
    match result {
        Ok(value) => panic!("returned {value:?}, not a `{code}` failure"),
        Err(err) => assert!(
            err.kind() == ErrorKind::ServerError && err.code() == code,
            "failed with `{err}`, not `{code}`"
        ),
    }
}
