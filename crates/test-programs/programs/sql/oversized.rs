//! Queries over a backend that states a 4 KiB result limit, against the
//! `SQLite` default.
//!
//! - A result within the limit arrives whole.
//! - A result past the limit is `invalid`. Its statement fails at row 1,001,
//!   so `invalid` rather than that failure shows the backend stopped reading
//!   rows once they passed the limit.

#![cfg(target_arch = "wasm32")]

use omnia_sdk::sql::store;
use omnia_sdk::sql::types::{Error, ResultSet, Value};

omnia_sdk::command::export!(scenario);

const WITHIN: &str = "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT 10) \
                      SELECT n FROM r";
const PAST: &str = "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT 2000) \
                    SELECT n, CASE WHEN n > 1000 THEN abs($1) ELSE n END AS v FROM r";

async fn scenario() {
    let database = store::open("default".to_owned()).await.expect("open");

    // a result within the limit
    let ResultSet { rows, finished, .. } =
        database.query(WITHIN.to_owned(), vec![]).await.expect("query within the limit");
    let rows = rows.collect().await;
    finished.await.expect("finished");
    assert_eq!(rows.len(), 10, "{rows:?}");

    // a result past the limit
    let overflows = vec![Some(Value::Int64(i64::MIN))];
    let past = database.query(PAST.to_owned(), overflows).await.map(drop);
    assert!(matches!(&past, Err(Error::Invalid(message)) if message.contains("limit")), "{past:?}");
}
