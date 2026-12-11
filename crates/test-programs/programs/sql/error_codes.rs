//! Every `omnia:sql` error case reaches the guest as its own code: a
//! `BadGateway` for `unavailable`, and a `ServerError` for the rest.
//!
//! - The default backend fails a malformed statement itself.
//! - The suite's faulting backend fails the rest by database name, and serves
//!   `untransacted` with no transactions.

#![cfg(target_arch = "wasm32")]

use std::fmt::Debug;

use omnia_sdk::Result;
use omnia_sdk::sql::transactions::{self, Transaction};
use omnia_sdk::sql::{DEFAULT, Row, Value, store};

omnia_sdk::command::export!(scenario);

// each call opens its database, so the suite sees one open per call
async fn scenario() {
    // the default backend's own case
    expect_code(exec(DEFAULT, "SELEKT nonsense").await, 500, "invalid");

    // the faulting backend's chosen cases
    for (database, status, code) in [
        ("denied", 500, "denied"),
        ("unsupported", 500, "unsupported"),
        ("unavailable", 502, "unavailable"),
        ("other", 500, "other"),
    ] {
        expect_code(query(database, "SELECT 1", &[]).await, status, code);
    }
    expect_code(begin("untransacted").await, 500, "unsupported");
}

async fn query(database: &str, sql: &str, params: &[Value]) -> Result<Vec<Row>> {
    store::open(database.to_owned()).await?.query_as(sql, params).await
}

async fn exec(database: &str, sql: &str) -> Result<u64> {
    store::open(database.to_owned()).await?.exec(sql, &[]).await
}

async fn begin(database: &str) -> Result<Transaction> {
    let database = store::open(database.to_owned()).await?;
    Ok(transactions::begin(&database).await?)
}

fn expect_code<T: Debug>(result: Result<T>, status: u16, code: &str) {
    match result {
        Ok(value) => panic!("returned {value:?}, not a `{code}` failure"),
        Err(err) => {
            assert_eq!((err.status().as_u16(), err.code()), (status, code), "{err}");
        }
    }
}
