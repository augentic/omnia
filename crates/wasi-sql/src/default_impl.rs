//! Default `SQLite` implementation of `omnia:sql`.
//!
//! This is a lightweight implementation for development use only.

use std::collections::{BTreeMap, HashMap};
use std::env::{self, VarError};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::{fmt, iter};

use anyhow::{Context, Result, ensure};
use futures::FutureExt;
use omnia_core::Connect;
use parking_lot::Mutex;
use rusqlite::config::DbConfig;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::{Value as SqliteValue, ValueRef};
use rusqlite::{
    Connection as SqliteConnection, ErrorCode, InterruptHandle, Statement as SqliteStatement, ffi,
};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard};
use tracing::instrument;

use crate::resource::{Connection, FutureResult};
use crate::{Error, Field, Limits, ResultSet, Row, SqlClient, Statement, Value};

const DEFAULT: &str = "default";

/// The databases a [`SqlDefault`] opens, by the name a guest opens each under.
///
/// [`FromEnv`](omnia_core::FromEnv) reads them from the environment:
///
/// - `SQL_DATABASE` is the URI of the `default` database, one in-memory
///   database shared across the process when unset.
/// - `SQL_DATABASES` lists the further names, comma-separated.
/// - `SQL_DATABASE__<NAME>` is the URI of the listed name `<name>`, a private
///   in-memory database when unset.
#[derive(Clone, Debug)]
pub struct ConnectOptions {
    /// The `SQLite` URI of the `default` database.
    pub database: String,

    /// The `SQLite` URI of each further database, by name.
    pub databases: BTreeMap<String, String>,
}

impl omnia_core::FromEnv for ConnectOptions {
    fn load_env() -> Result<Self> {
        let database = var("SQL_DATABASE")?.unwrap_or_else(|| "file::memory:?cache=shared".into());
        let mut databases = BTreeMap::new();
        for name in var("SQL_DATABASES")?.unwrap_or_default().split(',').map(str::trim) {
            if name.is_empty() {
                continue;
            }
            let uri = var(&format!("SQL_DATABASE__{}", name.to_ascii_uppercase()))?;
            databases.insert(name.to_owned(), uri.unwrap_or_else(|| ":memory:".into()));
        }
        Ok(Self { database, databases })
    }
}

fn var(key: &str) -> Result<Option<String>> {
    match env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading `{key}`")),
    }
}

/// Default `SQLite` backend for `omnia:sql`.
///
/// It holds one connection per declared database, and opening any other name
/// fails with [`Error::NotFound`]. Names match case-insensitively. Dates,
/// times, and timestamps are stored as the text they are given.
///
/// Every handle on a database shares its connection, so one statement runs on
/// it at a time:
///
/// - A call waits for another call's statement, and for a transaction another
///   handle holds. It fails with [`Error::Unavailable`] after five seconds in
///   all.
/// - A call dropped while it waits never runs.
/// - A call dropped while its statement runs interrupts the statement, which
///   undoes what the statement changed. An interrupted write inside a
///   transaction rolls the whole transaction back.
///
/// It refuses, with [`Error::Denied`], the statements that reach a file
/// beyond its database:
///
/// - `ATTACH` and `DETACH`;
/// - `VACUUM`, which attaches the database it writes;
/// - `PRAGMA temp_store_directory` and `PRAGMA data_store_directory`.
///
/// It runs in `SQLite`'s defensive mode, so ordinary SQL cannot corrupt a
/// database file.
#[derive(Debug, Clone)]
pub struct SqlDefault {
    // keyed by upper-cased name
    databases: Arc<HashMap<String, Arc<Database>>>,
}

impl Connect for SqlDefault {
    type ConnectOptions = ConnectOptions;

    #[instrument]
    async fn connect_with(options: Self::ConnectOptions) -> Result<Self> {
        let declared = iter::once((DEFAULT, &options.database))
            .chain(options.databases.iter().map(|(name, uri)| (name.as_str(), uri)));

        // open now, so a bad database path fails connect rather than the first query
        let mut databases = HashMap::new();
        for (name, uri) in declared {
            tracing::debug!("opening SQLite database `{name}` at: {uri}");
            let conn = open_confined(uri)
                .with_context(|| format!("failed to open SQLite database `{name}`"))?;
            let database = Arc::new(Database::new(name.to_owned(), conn));
            let replaced = databases.insert(name.to_ascii_uppercase(), database);
            ensure!(replaced.is_none(), "SQLite database `{name}` is declared twice");
        }

        Ok(Self {
            databases: Arc::new(databases),
        })
    }
}

impl SqlClient for SqlDefault {
    fn open(&self, name: String) -> FutureResult<Arc<dyn Connection>> {
        tracing::trace!("opening SQL connection `{name}`");
        let database = self.databases.get(&name.to_ascii_uppercase()).map(Arc::clone);

        async move {
            let Some(database) = database else {
                return Err(Error::NotFound(format!("database `{name}` is not declared")).into());
            };
            Ok(Arc::new(SqliteConn::new(database)) as Arc<dyn Connection>)
        }
        .boxed()
    }
}

// A connection that reaches no file beyond its own database, and whose schema
// ordinary SQL cannot corrupt.
fn open_confined(uri: &str) -> rusqlite::Result<SqliteConnection> {
    let mut conn = SqliteConnection::open(uri)?;
    conn.authorizer(Some(authorize))?;
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    Ok(conn)
}

// The pragmas that move where `SQLite` writes files, for every connection in
// the process.
const HOST_PRAGMAS: [&str; 2] = ["temp_store_directory", "data_store_directory"];

// `SQLite` names an attached file only when the statement spells it as a
// literal, so `ATTACH` and `DETACH` are refused by action code. `VACUUM`
// attaches the database it writes, so it is refused with them.
fn authorize(context: AuthContext<'_>) -> Authorization {
    match context.action {
        AuthAction::Attach { .. }
        | AuthAction::Detach { .. }
        | AuthAction::Unknown {
            code: ffi::SQLITE_ATTACH | ffi::SQLITE_DETACH,
            ..
        } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. }
            if HOST_PRAGMAS.iter().any(|name| pragma_name.eq_ignore_ascii_case(name)) =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }
}

// How long a call waits for the database, behind another call's statement or
// another handle's transaction, which matches rusqlite's busy timeout.
const TRANSACTION_WAIT: Duration = Duration::from_secs(5);

// One declared database, whose connection every handle shares.
struct Database {
    name: String,
    session: Arc<AsyncMutex<Session>>,
    released: Notify,
    // interrupts whichever statement runs on the connection, so only the
    // call whose statement runs fires it
    interrupt: InterruptHandle,
    // a copy of `Session::holder`, 0 for none, so a handle that holds no
    // transaction drops without taking the lock
    holder: AtomicU64,
    next_handle: AtomicU64,
}

#[derive(Debug)]
struct Session {
    conn: SqliteConnection,
    holder: Option<u64>,
}

impl Database {
    fn new(name: String, conn: SqliteConnection) -> Self {
        Self {
            name,
            interrupt: conn.get_interrupt_handle(),
            session: Arc::new(AsyncMutex::new(Session { conn, holder: None })),
            released: Notify::new(),
            holder: AtomicU64::new(0),
            next_handle: AtomicU64::new(1),
        }
    }

    // Takes the session once no other handle's transaction holds it. Both
    // waits share one deadline, and neither holds a thread.
    async fn take(&self, handle: u64) -> Result<OwnedMutexGuard<Session>> {
        let taken = async {
            loop {
                let mut released = pin!(self.released.notified());
                released.as_mut().enable();
                let session = Arc::clone(&self.session).lock_owned().await;
                if session.holder.is_none_or(|holder| holder == handle) {
                    return session;
                }
                drop(session);
                released.await;
            }
        };
        tokio::time::timeout(TRANSACTION_WAIT, taken).await.map_err(|_elapsed| {
            let name = &self.name;
            Error::Unavailable(format!("database `{name}` is busy with another call")).into()
        })
    }

    fn hold(&self, session: &mut Session, handle: u64) {
        session.holder = Some(handle);
        self.holder.store(handle, Ordering::Release);
    }

    fn release(&self, session: &mut Session) {
        session.holder = None;
        self.holder.store(0, Ordering::Release);
        self.released.notify_waiters();
    }

    // A failed `COMMIT` leaves the transaction open, for the rollback that
    // follows it.
    fn finish(&self, session: &mut Session, sql: &'static str) -> Result<()> {
        let finished = session.conn.execute_batch(sql);
        if session.conn.is_autocommit() {
            self.release(session);
        }
        finished.map_err(|err| failure(err, &format!("failed to run `{sql}`")))
    }
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database").field("name", &self.name).finish_non_exhaustive()
    }
}

// Where a call's work stands, shared by the call's future and the blocking
// work that runs its statement.
#[derive(Debug, Default)]
struct Turn(Mutex<Stage>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Waiting,
    Running,
    Dropped,
    Done,
}

impl Turn {
    // false once the call was dropped, so its work never starts
    fn start(&self) -> bool {
        let mut stage = self.0.lock();
        if *stage == Stage::Dropped {
            return false;
        }
        *stage = Stage::Running;
        true
    }

    // Marks the call's own statements done, before any cleanup the work runs
    // after them, so an interrupt never reaches the cleanup.
    fn finish(&self) {
        let mut stage = self.0.lock();
        if *stage == Stage::Running {
            *stage = Stage::Done;
        }
    }

    fn dropped(&self) -> bool {
        *self.0.lock() == Stage::Dropped
    }
}

// Held by a call's future. Dropping the call stops its work: before it
// starts, or by interrupting its statement while it runs. The interrupt fires
// under the turn's lock, so it cannot reach a statement that runs after the
// call's own.
struct Interrupt {
    turn: Arc<Turn>,
    database: Arc<Database>,
}

impl Drop for Interrupt {
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the interrupt fires under the lock, so no later statement can start first"
    )]
    fn drop(&mut self) {
        let mut stage = self.turn.0.lock();
        match *stage {
            Stage::Waiting => *stage = Stage::Dropped,
            Stage::Running => {
                *stage = Stage::Dropped;
                self.database.interrupt.interrupt();
            }
            Stage::Dropped | Stage::Done => {}
        }
    }
}

// The calls in flight share the handle, so the rollback a drop runs waits for
// the last of them to finish.
#[derive(Debug)]
struct SqliteConn(Arc<Handle>);

#[derive(Debug)]
struct Handle {
    database: Arc<Database>,
    id: u64,
}

impl SqliteConn {
    fn new(database: Arc<Database>) -> Self {
        let id = database.next_handle.fetch_add(1, Ordering::Relaxed);
        Self(Arc::new(Handle { database, id }))
    }

    // rusqlite blocks, so its work runs on a blocking thread, which a call
    // takes only once it holds the database
    fn blocking<T: Send + 'static>(
        &self, work: impl FnOnce(&Handle, &mut Session, &Turn) -> Result<T> + Send + 'static,
    ) -> FutureResult<T> {
        let handle = Arc::clone(&self.0);
        async move {
            let mut session = handle.database.take(handle.id).await?;
            let turn = Arc::new(Turn::default());
            let _interrupt = Interrupt {
                turn: Arc::clone(&turn),
                database: Arc::clone(&handle.database),
            };
            tokio::task::spawn_blocking(move || {
                if !turn.start() {
                    anyhow::bail!("the call was dropped before it ran");
                }
                let outcome = work(&handle, &mut session, &turn);
                turn.finish();
                outcome
            })
            .await
            .context("SQLite task panicked")?
        }
        .boxed()
    }

    // transaction control runs to its end once it starts
    fn controlling(
        &self, work: impl FnOnce(&Handle, &mut Session) -> Result<()> + Send + 'static,
    ) -> FutureResult<()> {
        self.blocking(move |handle, session, turn| {
            turn.finish();
            work(handle, session)
        })
    }
}

impl Connection for SqliteConn {
    fn query(&self, sql: String, params: Vec<Value>) -> FutureResult<Vec<Row>> {
        let selected = self.select(sql, params);
        async move { Ok(selected.await?.rows) }.boxed()
    }

    fn execute(&self, sql: String, params: Vec<Value>) -> FutureResult<u64> {
        tracing::trace!("executing statement: {sql}");
        self.blocking(move |handle, session, turn| {
            handle.run(session, turn, |conn| execute(conn, &sql, &params))
        })
    }

    fn batch(&self, statements: Vec<Statement>) -> FutureResult<Vec<u64>> {
        tracing::trace!("executing a batch of {} statements", statements.len());
        self.blocking(move |handle, session, turn| {
            handle.run(session, turn, |conn| {
                let tx = conn.transaction().map_err(|err| failure(err, "failed to begin batch"))?;
                let counts = statements
                    .iter()
                    .map(|statement| {
                        anyhow::ensure!(!turn.dropped(), "the batch was dropped as it ran");
                        execute(&tx, &statement.sql, &statement.params)
                    })
                    .collect::<Result<Vec<_>>>()?;
                tx.commit().map_err(|err| failure(err, "failed to commit batch"))?;
                Ok(counts)
            })
        })
    }

    fn select(&self, sql: String, params: Vec<Value>) -> FutureResult<ResultSet> {
        self.select_within(sql, params, Limits { max_bytes: u64::MAX })
    }

    fn select_within(
        &self, sql: String, params: Vec<Value>, limits: Limits,
    ) -> FutureResult<ResultSet> {
        tracing::trace!("executing query: {sql}");
        self.blocking(move |handle, session, turn| {
            handle.run(session, turn, |conn| select(conn, &sql, &params, limits))
        })
    }

    fn begin(&self) -> FutureResult<()> {
        self.controlling(Handle::begin)
    }

    fn commit(&self) -> FutureResult<()> {
        self.controlling(Handle::commit)
    }

    fn rollback(&self) -> FutureResult<()> {
        self.controlling(Handle::rollback)
    }
}

impl Handle {
    // SQLite can run transaction control the host's check misses, since it
    // skips a leading byte-order mark and does not nest block comments, so a
    // call is refused for what it did to a transaction it does not own.
    fn run<T>(
        &self, session: &mut Session, turn: &Turn,
        work: impl FnOnce(&mut SqliteConnection) -> Result<T>,
    ) -> Result<T> {
        let held = session.holder == Some(self.id);
        let outcome = work(&mut session.conn);
        turn.finish();

        match (held, session.conn.is_autocommit()) {
            (false, false) => {
                drop(session.conn.execute_batch("ROLLBACK"));
                Err(control("opened"))
            }
            // SQLite also ends a transaction itself, on some failures and on
            // an interrupted write
            (true, true) => {
                self.database.release(session);
                outcome?;
                Err(control("ended"))
            }
            _ => outcome,
        }
    }

    fn begin(&self, session: &mut Session) -> Result<()> {
        session.conn.execute_batch("BEGIN").map_err(|err| failure(err, "failed to begin"))?;
        self.database.hold(session, self.id);
        Ok(())
    }

    fn commit(&self, session: &mut Session) -> Result<()> {
        if session.holder != Some(self.id) {
            return Err(Error::Invalid("no transaction is open to commit".to_owned()).into());
        }
        self.database.finish(session, "COMMIT")
    }

    fn rollback(&self, session: &mut Session) -> Result<()> {
        if session.holder != Some(self.id) {
            return Ok(());
        }
        self.database.finish(session, "ROLLBACK")
    }
}

// A drop can run on an executor thread, so the rollback goes to a blocking
// thread whenever a runtime is there to take it.
impl Drop for Handle {
    fn drop(&mut self) {
        if self.database.holder.load(Ordering::Acquire) != self.id {
            return;
        }
        let database = Arc::clone(&self.database);
        let id = self.id;
        let rollback = move || {
            let mut session = database.session.blocking_lock();
            if session.holder == Some(id) {
                drop(database.finish(&mut session, "ROLLBACK"));
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(rollback)),
            Err(_) => rollback(),
        }
    }
}

fn control(did: &str) -> anyhow::Error {
    Error::Invalid(format!("the statement {did} a transaction, which only `transactions` may do"))
        .into()
}

// `SQLITE_BUSY` and `SQLITE_LOCKED` mean another connection holds the
// database, so a later call may succeed. `SQLITE_AUTH` is a statement the
// connection refuses, which `VACUUM` reports only when it runs.
fn failure(err: rusqlite::Error, context: &str) -> anyhow::Error {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
            Error::Unavailable(format!("{context}: {err}")).into()
        }
        Some(ErrorCode::AuthorizationForStatementDenied) => {
            Error::Denied(format!("{context}: {err}")).into()
        }
        _ => anyhow::Error::new(err).context(context.to_owned()),
    }
}

fn select(
    conn: &SqliteConnection, sql: &str, params: &[Value], limits: Limits,
) -> Result<ResultSet> {
    let mut stmt = prepare(conn, sql, params)?;
    let columns: Vec<String> = stmt.column_names().map(ToString::to_string).collect();

    let mut rows = stmt.raw_query();
    let mut selected = Vec::new();
    let mut size = 0_u64;
    while let Some(row) = rows.next().map_err(|err| failure(err, "failed to fetch row"))? {
        let mut fields = Vec::with_capacity(columns.len());
        for (i, name) in columns.iter().enumerate() {
            let value = row.get_ref(i).context("failed to get column value")?;
            fields.push(Field {
                name: name.clone(),
                value: from_sqlite(value)?,
            });
        }
        let row = Row { fields };
        size = size.saturating_add(row.byte_size());
        if size > limits.max_bytes {
            let max_bytes = limits.max_bytes;
            return Err(Error::Invalid(format!(
                "the result passes its backend's limit of {max_bytes} bytes"
            ))
            .into());
        }
        selected.push(row);
    }

    Ok(ResultSet {
        columns,
        rows: selected,
    })
}

// `changes` still counts the last insert, update, or delete after DDL, so it
// is read only when `total_changes` moved.
fn execute(conn: &SqliteConnection, sql: &str, params: &[Value]) -> Result<u64> {
    let mut stmt = prepare(conn, sql, params)?;
    let before = conn.total_changes();
    stmt.raw_execute().map_err(|err| failure(err, "failed to execute statement"))?;
    Ok(if conn.total_changes() == before { 0 } else { conn.changes() })
}

// a statement that does not prepare or bind is the caller's to fix, unless
// the connection refuses it
fn prepare<'conn>(
    conn: &'conn SqliteConnection, sql: &str, params: &[Value],
) -> Result<SqliteStatement<'conn>> {
    let mut stmt = conn.prepare(sql).map_err(|err| match err.sqlite_error_code() {
        Some(ErrorCode::AuthorizationForStatementDenied) => {
            failure(err, "failed to prepare statement")
        }
        _ => Error::Invalid(format!("failed to prepare statement: {err}")).into(),
    })?;
    bind(&mut stmt, params)
        .map_err(|err| Error::Invalid(format!("failed to bind parameters: {err:#}")))?;
    Ok(stmt)
}

// `SQLite` numbers `$n` slots by first appearance, not by `n`: positional
// binding would hand `$2` the first value in `SET name = $2 WHERE id = $1`.
fn bind(stmt: &mut SqliteStatement<'_>, params: &[Value]) -> Result<()> {
    let count = stmt.parameter_count();
    ensure!(count == params.len(), "the statement takes {count} parameters, not {}", params.len());

    for slot in 1..=count {
        let value = match stmt.parameter_name(slot) {
            None => &params[slot - 1],
            Some(name) => {
                let number = name
                    .strip_prefix(['$', '?'])
                    .and_then(|number| number.parse::<usize>().ok())
                    .with_context(|| {
                        format!("unsupported placeholder `{name}`; use `?`, `?n`, or `$n`")
                    })?;
                number
                    .checked_sub(1)
                    .and_then(|index| params.get(index))
                    .with_context(|| format!("placeholder `{name}` has no supplied value"))?
            }
        };
        stmt.raw_bind_parameter(slot, to_sqlite(value))?;
    }

    Ok(())
}

// A `u64` is stored as its raw bits, the `SQLite` convention: its integers
// are always signed 64-bit, and readers reinterpret.
fn to_sqlite(value: &Value) -> SqliteValue {
    match value {
        Value::Int32(Some(i)) => SqliteValue::Integer(i64::from(*i)),
        Value::Int64(Some(i)) => SqliteValue::Integer(*i),
        Value::Uint32(Some(u)) => SqliteValue::Integer(i64::from(*u)),
        Value::Uint64(Some(u)) => SqliteValue::Integer(u.cast_signed()),
        Value::Float(Some(f)) => SqliteValue::Real(f64::from(*f)),
        Value::Double(Some(f)) => SqliteValue::Real(*f),
        Value::Boolean(Some(b)) => SqliteValue::Integer(i64::from(*b)),
        Value::Str(Some(s))
        | Value::Date(Some(s))
        | Value::Time(Some(s))
        | Value::Timestamp(Some(s)) => SqliteValue::Text(s.clone()),
        Value::Binary(Some(b)) => SqliteValue::Blob(b.clone()),
        Value::Int32(None)
        | Value::Int64(None)
        | Value::Uint32(None)
        | Value::Uint64(None)
        | Value::Float(None)
        | Value::Double(None)
        | Value::Boolean(None)
        | Value::Str(None)
        | Value::Date(None)
        | Value::Time(None)
        | Value::Timestamp(None)
        | Value::Binary(None) => SqliteValue::Null,
    }
}

fn from_sqlite(value: ValueRef) -> Result<Value> {
    match value {
        ValueRef::Null => Ok(Value::Str(None)),
        ValueRef::Integer(i) => Ok(Value::Int64(Some(i))),
        ValueRef::Real(f) => Ok(Value::Double(Some(f))),
        ValueRef::Text(t) => {
            let s = std::str::from_utf8(t).context("invalid UTF-8 in text value")?;
            Ok(Value::Str(Some(s.to_string())))
        }
        ValueRef::Blob(b) => Ok(Value::Binary(Some(b.to_vec()))),
    }
}
