//! Statements that never finish on their own, against the `SQLite` default.
//!
//! - A call behind a running statement, on another handle, is `unavailable`
//!   once its wait runs out.
//! - A call dropped while it waits behind a running statement never runs.
//! - A running statement the guest drops is interrupted, so the next
//!   statement runs.
//! - A running query in a transaction, dropped and then followed by the
//!   transaction itself, is interrupted, and the transaction rolls back.

#![cfg(target_arch = "wasm32")]

use std::pin::pin;

use futures::future::{self, Either};
use omnia_sdk::sql::database::Database;
use omnia_sdk::sql::types::{Error, ResultSet, Value};
use omnia_sdk::sql::{store, transactions};
use wasip3::clocks::monotonic_clock::wait_for;

omnia_sdk::command::export!(scenario);

const RUNAWAY: &str =
    "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT count(*) FROM r";
const INSERT: &str = "INSERT INTO items (id, name) VALUES ($1, $2)";
const SETTLE: u64 = 100_000_000;

async fn scenario() {
    let database = store::open("default".to_owned()).await.expect("open");
    let second = store::open("default".to_owned()).await.expect("open a second handle");
    let create = "CREATE TABLE items (id BIGINT PRIMARY KEY, name TEXT NOT NULL)";
    database.execute(create.to_owned(), vec![]).await.expect("create");

    // a call behind a running statement
    let runaway = Box::pin(database.query(RUNAWAY.to_owned(), vec![]));
    let behind = Box::pin(async {
        wait_for(SETTLE).await;
        second.query("SELECT 1".to_owned(), vec![]).await.map(drop)
    });
    let Either::Right((behind, runaway)) = future::select(runaway, behind).await else {
        panic!("the runaway query finished");
    };
    assert!(matches!(behind, Err(Error::Unavailable(_))), "{behind:?}");
    drop(runaway);

    // a call dropped while it waits
    let mut runaway = Box::pin(database.query(RUNAWAY.to_owned(), vec![]));
    let mut waiting = Box::pin(async {
        wait_for(SETTLE).await;
        second.execute(INSERT.to_owned(), item(1, "waited")).await
    });
    let both = future::join(runaway.as_mut(), waiting.as_mut());
    let Either::Right(((), _)) = future::select(pin!(both), pin!(wait_for(2 * SETTLE))).await
    else {
        panic!("the runaway query finished");
    };
    drop(waiting);
    drop(runaway);

    // the next statement runs
    usable(&second).await;

    // a running query in a dropped transaction
    let transaction = transactions::begin(&database).await.expect("begin");
    let inserted = transaction.execute(INSERT.to_owned(), item(2, "rolled back")).await;
    assert_eq!(inserted.expect("insert"), 1);
    let runaway = Box::pin(transaction.query(RUNAWAY.to_owned(), vec![]));
    let Either::Right(((), runaway)) = future::select(runaway, pin!(wait_for(SETTLE))).await else {
        panic!("the runaway query finished");
    };
    drop(runaway);
    drop(transaction);
    usable(&second).await;
}

async fn usable(database: &Database) {
    let selected = database.query("SELECT 1".to_owned(), vec![]).await;
    let ResultSet { rows, finished, .. } = selected.expect("a statement after the runaway");
    let rows = rows.collect().await;
    finished.await.expect("finished");
    assert_eq!(rows.len(), 1, "{rows:?}");
}

fn item(id: i64, name: &str) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text(name.to_owned()))]
}
