//! Transactions walked end to end against the `SQLite` default: over the raw
//! `omnia:sql` bindings for what the SDK cannot reach, then through the SDK's
//! helpers inside an axum handler.
//!
//! - `rollback` after `rollback` succeeds, and every call after `commit` is
//!   `invalid`.
//! - A transaction outlives the `database` handle it began on.
//! - A read on the database, joined with the transaction's `rollback`, waits
//!   for it and never sees the uncommitted row.
//! - `SAVEPOINT` is `invalid`, and ends the transaction.
//! - A `BEGIN` behind a byte-order mark passes the host's check, and the
//!   backend refuses it as `invalid`, leaving the database usable.
//! - axum's `Handler` bound requires a `Send` future, so the guest build
//!   checks it for a handler that runs `Database::transaction`, and for a fn
//!   over `&impl Executor` whatever the executor.
//! - Work that returns `Ok` commits, and work that returns `Err` rolls back
//!   and fails with that error.
//! - A fn over `&impl Executor` runs in a transaction and on the database
//!   alike.
//! - `params!` binds each argument, and a tuple decodes its row by position.

#![cfg(target_arch = "wasm32")]

use axum::Json;
use axum::handler::Handler;
use omnia_sdk::sql::database::Database;
use omnia_sdk::sql::types::{Error, ResultSet, Value};
use omnia_sdk::sql::{self, Executor, store, transactions};
use omnia_sdk::{Result, bad_request};
use serde::Deserialize;

omnia_sdk::command::export!(scenario);

const INSERT: &str = "INSERT INTO items (id, name) VALUES ($1, $2)";
const QUOTA: i64 = 2;

#[derive(Deserialize)]
struct Item {
    id: i64,
    name: String,
}

async fn scenario() {
    let database = store::open("default".to_owned()).await.expect("open");
    let create = "CREATE TABLE items (id BIGINT PRIMARY KEY, name TEXT NOT NULL)";
    database.execute(create.to_owned(), vec![]).await.expect("create");

    // a second rollback succeeds
    let rolled_back = transactions::begin(&database).await.expect("begin");
    rolled_back.rollback().await.expect("rollback");
    rolled_back.rollback().await.expect("a second rollback");

    // every call after a commit is `invalid`
    let committed = transactions::begin(&database).await.expect("begin");
    let inserted = committed.execute(INSERT.to_owned(), item(1, "committed")).await;
    assert_eq!(inserted.expect("insert"), 1);
    committed.commit().await.expect("commit");
    let calls = [
        ("execute", committed.execute(INSERT.to_owned(), item(2, "late")).await.map(drop)),
        ("query", committed.query("SELECT 1".to_owned(), vec![]).await.map(drop)),
        ("commit", committed.commit().await),
        ("rollback", committed.rollback().await),
    ];
    for (call, result) in calls {
        assert!(matches!(result, Err(Error::Invalid(_))), "{call} after a commit: {result:?}");
    }

    // a transaction outlives the handle it began on
    let opened = store::open("default".to_owned()).await.expect("open");
    let outliving = transactions::begin(&opened).await.expect("begin");
    drop(opened);
    let inserted = outliving.execute(INSERT.to_owned(), item(3, "outlived")).await;
    assert_eq!(inserted.expect("insert"), 1);
    outliving.commit().await.expect("commit");

    // a read joined with the rollback waits for it
    let pending = transactions::begin(&database).await.expect("begin");
    let inserted = pending.execute(INSERT.to_owned(), item(4, "uncommitted")).await;
    assert_eq!(inserted.expect("insert"), 1);
    let (read, rollback) = futures::join!(names(&database), pending.rollback());
    rollback.expect("rollback");
    assert_eq!(read, ["committed", "outlived"], "a read saw an uncommitted row");

    // `SAVEPOINT` is refused, and ends the transaction
    let saving = transactions::begin(&database).await.expect("begin");
    let inserted = saving.execute(INSERT.to_owned(), item(5, "saving")).await;
    assert_eq!(inserted.expect("insert"), 1);
    let savepoint = saving.execute("SAVEPOINT inner".to_owned(), vec![]).await;
    assert!(matches!(savepoint, Err(Error::Invalid(_))), "{savepoint:?}");
    let after = saving.execute(INSERT.to_owned(), item(6, "after")).await;
    assert!(matches!(after, Err(Error::Invalid(_))), "{after:?}");
    drop(saving);

    // the backend refuses a `BEGIN` the host's check reads past
    let hidden = database.execute("\u{feff}BEGIN".to_owned(), vec![]).await;
    assert!(
        matches!(&hidden, Err(Error::Invalid(message)) if message.contains("opened a transaction")),
        "{hidden:?}"
    );
    let inserted = database.execute(INSERT.to_owned(), item(7, "usable")).await;
    assert_eq!(inserted.expect("insert"), 1);
    assert_eq!(names(&database).await, ["committed", "outlived", "usable"]);

    handler_scope().await;
}

// the SDK's `Database::transaction` inside an axum handler
async fn handler_scope() {
    fn assert_handler<H: Handler<T, ()>, T>(handler: H) -> H {
        handler
    }
    fn assert_send<E: Executor>(db: &E) -> impl Future<Output = Result<i64>> + Send + '_ {
        count(db)
    }

    let db = sql::open(sql::DEFAULT).await.expect("open");
    let create = "CREATE TABLE placed (id BIGINT PRIMARY KEY, name TEXT NOT NULL)";
    db.exec(create, sql::params![]).await.expect("create");
    let place = assert_handler(place);

    let Json(first) = place(placed(1, "kept")).await.expect("the first item fits");
    assert_eq!(first, [(1, "kept".to_owned())]);
    let Json(both) = place(placed(2, "second")).await.expect("the second item fits");
    assert_eq!(both, [(1, "kept".to_owned()), (2, "second".to_owned())]);

    let err = place(placed(3, "refused")).await.expect_err("the third item is over quota");
    assert_eq!(err.code(), "bad_request", "{err}");
    assert_eq!(assert_send(&db).await.expect("count"), QUOTA, "the refused insert rolled back");
}

async fn place(Json(item): Json<Item>) -> Result<Json<Vec<(i64, String)>>> {
    let db = sql::open(sql::DEFAULT).await?;
    let insert = "INSERT INTO placed (id, name) VALUES ($1, $2)";
    db.transaction(async |tx| {
        tx.exec(insert, sql::params![item.id, item.name.as_str()]).await?;
        if count(tx).await? > QUOTA {
            return Err(bad_request!("over the quota of {QUOTA} items"));
        }
        Ok(())
    })
    .await?;
    Ok(Json(db.query_as("SELECT id, name FROM placed ORDER BY id", sql::params![]).await?))
}

async fn count(db: &impl Executor) -> Result<i64> {
    let counted: Option<(i64,)> =
        db.query_opt("SELECT COUNT(*) FROM placed", sql::params![]).await?;
    Ok(counted.map_or(0, |(count,)| count))
}

fn placed(id: i64, name: &str) -> Json<Item> {
    Json(Item {
        id,
        name: name.to_owned(),
    })
}

fn item(id: i64, name: &str) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text(name.to_owned()))]
}

async fn names(database: &Database) -> Vec<String> {
    let selected = database.query("SELECT name FROM items ORDER BY id".to_owned(), vec![]).await;
    let ResultSet { rows, finished, .. } = selected.expect("select");
    let rows = rows.collect().await;
    finished.await.expect("finished");
    rows.into_iter()
        .map(|row| match &row[..] {
            [Some(Value::Text(name))] => name.clone(),
            other => panic!("read {other:?}"),
        })
        .collect()
}
