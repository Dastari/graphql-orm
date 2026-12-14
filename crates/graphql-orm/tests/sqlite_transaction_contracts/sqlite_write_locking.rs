//! SQLite `StateMachine` lease cancellation, failed-commit in-memory preservation, and
//! deferred `TransactionMode::Default` contracts (#1554).
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

use graphql_orm::prelude::*;
use sqlx::{
    Connection as _,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "defer_retention_items",
    plural = "DeferRetentionItems"
)]
struct DeferRetentionItem {
    #[primary_key]
    id: graphql_orm::uuid::Uuid,
    #[sortable]
    note: String,
}

#[derive(Clone, Default)]
struct ErrorCollector {
    errors: Arc<Mutex<Vec<String>>>,
}

impl ErrorCollector {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.errors.lock().unwrap())
    }
}

impl PostCommitErrorHandler<SqliteBackend> for ErrorCollector {
    fn on_post_commit_error<'a>(
        &'a self,
        _db: &'a Database<SqliteBackend>,
        error: &'a str,
    ) -> graphql_orm::futures::future::BoxFuture<'a, ()> {
        self.errors.lock().unwrap().push(error.to_string());
        Box::pin(async {})
    }
}

#[derive(Clone)]
struct DeferReadWriteHook {
    tag: &'static str,
}

impl graphql_orm::graphql::orm::MutationHook<SqliteBackend> for DeferReadWriteHook {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        context: &'a mut MutationContext<'_, SqliteBackend>,
        event: &'a MutationEvent,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let tag = self.tag;
        Box::pin(async move {
            if event.entity_name == "DeferRetentionItem"
                && event.action == ChangeAction::Created
                && event.phase == MutationPhase::After
            {
                let item_id = event.id.clone();
                context.defer(move |db| async move {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM defer_retention_items WHERE id = ?",
                    )
                    .bind(&item_id)
                    .fetch_one(db.pool())
                    .await
                    .map_err(|error| error.to_string())?;
                    if count != 1 {
                        return Err(format!(
                            "expected committed item {item_id}, got count={count}"
                        ));
                    }
                    sqlx::query("INSERT INTO after_commit_log (item_id, tag) VALUES (?, ?)")
                        .bind(&item_id)
                        .bind(tag)
                        .execute(db.pool())
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok::<(), String>(())
                });
            }
            Ok(())
        })
    }
}

struct LockFileDb {
    path: PathBuf,
    db: Database<SqliteBackend>,
    holder_pool: sqlx::SqlitePool,
}

impl Drop for LockFileDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-journal", self.path.display()));
    }
}

impl LockFileDb {
    async fn open(label: &str, max_connections: u32, journal_mode: SqliteJournalMode) -> Self {
        let path = std::env::temp_dir().join(format!(
            "graphql-orm-write-lock-{label}-{}.sqlite3",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let base_options = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .journal_mode(journal_mode)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(15));
        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(max_connections)
            .connect_with(base_options.clone())
            .await
            .unwrap();
        let holder_pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .connect_with(base_options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE lock_scratch (id INTEGER PRIMARY KEY, note TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let db = Database::<SqliteBackend>::new(pool);
        Self {
            path,
            db,
            holder_pool,
        }
    }
}

enum PollOutcome<T> {
    Cancelled,
    Finished(T),
}

struct CancelAfterPolls<F> {
    future: Pin<Box<F>>,
    remaining: usize,
}

impl<F: Future> Future for CancelAfterPolls<F> {
    type Output = PollOutcome<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.remaining == 0 {
            return Poll::Ready(PollOutcome::Cancelled);
        }
        self.remaining -= 1;
        match self.future.as_mut().poll(cx) {
            Poll::Ready(output) => Poll::Ready(PollOutcome::Finished(output)),
            Poll::Pending => Poll::Pending,
        }
    }
}

async fn cancel_after_polls<F: Future>(polls: usize, future: F) -> PollOutcome<F::Output> {
    CancelAfterPolls {
        future: Box::pin(future),
        remaining: polls,
    }
    .await
}

/// `Database::transaction(TransactionMode::StateMachine, ...)` on SQLite must:
/// 1. Never return a connection with an open transaction when cancelled during `BEGIN IMMEDIATE`.
/// 2. Preserve caller-built single-connection `sqlite::memory:` pools on post-`BEGIN` cancellation,
///    on clean failed commits (deferred foreign key violation), and when cancelled during
///    `close_uncertain`'s post-failed-commit probe.
#[tokio::test]
async fn sqlite_state_machine_transaction_cancel_and_failed_commit_contracts() {
    // 1. Poll-by-poll cancellation sweep on a 1-connection file pool (covers BEGIN IMMEDIATE window).
    let target = LockFileDb::open("tx-sm-cancel", 1, SqliteJournalMode::Delete).await;
    let mut cancelled = 0usize;
    let mut finished = false;
    for polls in 1..200 {
        let res = cancel_after_polls(
            polls,
            target
                .db
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        tx.execute(
                            "INSERT OR REPLACE INTO lock_scratch (id, note) VALUES (1, 'tx')",
                            &[],
                        )
                        .await
                        .map_err(|_| graphql_orm::graphql::errors::OrmPublicError::forbidden())?;
                        Ok(())
                    })
                }),
        )
        .await;
        match res {
            PollOutcome::Cancelled => {
                cancelled += 1;
                let mut conn = target.db.pool().acquire().await.unwrap();
                assert!(
                    !conn.is_in_transaction(),
                    "StateMachine transaction cancelled at poll {polls} leaked an open transaction"
                );
                let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
                tx.rollback().await.unwrap();
            }
            PollOutcome::Finished(outcome) => {
                outcome.unwrap();
                finished = true;
                break;
            }
        }
    }
    assert!(finished && cancelled >= 1);

    // 2. Caller-built single-connection `sqlite::memory:` pool (`Database::new(pool)`):
    // post-`BEGIN IMMEDIATE` cancellation and failed deferred-FK commit (including cancellation
    // mid-`close_uncertain` probe) keep the database intact.
    let mem_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .test_before_acquire(false)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .unwrap()
                .foreign_keys(true),
        )
        .await
        .unwrap();
    let mem_db = Database::<SqliteBackend>::new(mem_pool);
    sqlx::query("CREATE TABLE keep_parent (id INTEGER PRIMARY KEY)")
        .execute(mem_db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO keep_parent (id) VALUES (1)")
        .execute(mem_db.pool())
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE deferred_child (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL REFERENCES keep_parent(id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(mem_db.pool())
    .await
    .unwrap();

    // 2a. Explicit signal cancellation after `BEGIN IMMEDIATE` and an INSERT inside the callback.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let cancel_db = mem_db.clone();
    let task = tokio::spawn(async move {
        let _ = cancel_db
            .transaction(TransactionMode::StateMachine, |tx| {
                Box::pin(async move {
                    tx.execute("INSERT INTO keep_parent (id) VALUES (2)", &[])
                        .await
                        .unwrap();
                    let _ = entered_tx.send(());
                    std::future::pending::<()>().await;
                    Ok(())
                })
            })
            .await;
    });
    entered_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM keep_parent")
        .fetch_one(mem_db.pool())
        .await
        .unwrap_or_else(|error| {
            panic!("caller-built sqlite::memory: lost data on post-BEGIN cancel: {error}")
        });
    assert_eq!(count, 1);

    // 2b. Failed commit (deferred FK violation at COMMIT time) preserves raw in-memory DB,
    // including when cancelled at every await point across the failed commit and `close_uncertain`.
    for round in 0..5 {
        let mut sweep_finished = false;
        let mut sweep_cancelled = 0usize;
        for polls in 1..200 {
            let outcome = cancel_after_polls(
                polls,
                mem_db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        tx.execute(
                            "INSERT INTO deferred_child (id, parent_id) VALUES (1, 999)",
                            &[],
                        )
                        .await
                        .unwrap();
                        Ok(())
                    })
                }),
            )
            .await;
            let count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM keep_parent")
                .fetch_one(mem_db.pool())
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "caller-built sqlite::memory: lost data on failed commit sweep (round {round}, poll {polls}): {error}"
                    )
                });
            assert_eq!(count_after, 1);
            let mut conn = mem_db.pool().acquire().await.unwrap();
            assert!(!conn.is_in_transaction());
            let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
            tx.rollback().await.unwrap();
            drop(conn);

            match outcome {
                PollOutcome::Cancelled => {
                    sweep_cancelled += 1;
                }
                PollOutcome::Finished(result) => {
                    result.expect_err("deferred FK violation must fail at commit");
                    sweep_finished = true;
                    break;
                }
            }
        }
        assert!(
            sweep_finished && sweep_cancelled >= 1,
            "failed commit poll sweep (round {round}) finished={sweep_finished} cancelled={sweep_cancelled}"
        );
    }
}

/// Public `TransactionMode::Default` must remain deferred on SQLite so read-only application
/// transactions do not take the write lock or serialize behind a concurrent writer.
#[tokio::test]
async fn sqlite_default_transaction_stays_deferred_for_concurrent_readers() {
    let target = LockFileDb::open("default-stays-deferred", 2, SqliteJournalMode::Wal).await;
    sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'seed')")
        .execute(target.db.pool())
        .await
        .unwrap();

    // Hold a write lock on another connection.
    let mut holder = target
        .holder_pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (2, 'uncommitted')")
        .execute(&mut *holder)
        .await
        .unwrap();

    // A read-only `TransactionMode::Default` transaction must complete immediately without
    // waiting for `holder` to release the write lock.
    let count: i64 = target
        .db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let rows = tx
                    .fetch_rows("SELECT COUNT(*) AS c FROM lock_scratch", &[])
                    .await
                    .unwrap();
                Ok(SqliteBackend::try_get_i64(&rows[0], "c").unwrap())
            })
        })
        .await
        .unwrap();
    assert_eq!(count, 1);

    holder.rollback().await.unwrap();
}

async fn init_after_commit_tables(pool: &sqlx::SqlitePool) {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS defer_retention_items (id TEXT PRIMARY KEY, note TEXT NOT NULL)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS after_commit_log (id INTEGER PRIMARY KEY AUTOINCREMENT, item_id TEXT NOT NULL, tag TEXT NOT NULL)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS __graphql_orm_retention_context (table_name TEXT PRIMARY KEY)",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// `Database::transaction(TransactionMode::StateMachine, ...)` must release its pooled SQLite
/// write lease before emitting events and awaiting deferred after-commit actions so callbacks
/// that read and write through `Database` do not deadlock on 1-connection or saturated pools.
#[tokio::test]
async fn sqlite_state_machine_transaction_releases_lease_before_after_commit_actions() {
    // 1. 1-connection in-memory pools: both `connect_sqlite` and caller-built `Database::new`.
    let mem_connect = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let raw_mem_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .test_before_acquire(false)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .unwrap()
                .foreign_keys(true),
        )
        .await
        .unwrap();
    let mem_raw = Database::<SqliteBackend>::new(raw_mem_pool);

    for (label, mut db) in [("connect_sqlite", mem_connect), ("raw_memory", mem_raw)] {
        init_after_commit_tables(db.pool()).await;
        let errors = ErrorCollector::default();
        db.set_post_commit_error_handler(errors.clone());
        let item_id = graphql_orm::uuid::Uuid::new_v4().to_string();
        let expected_id = item_id.clone();

        db.transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.execute(
                    "INSERT INTO defer_retention_items (id, note) VALUES (?, ?)",
                    &[
                        SqlValue::String(item_id.clone()),
                        SqlValue::String(label.to_string()),
                    ],
                )
                .await
                .map_err(OrmPublicError::from)?;
                tx.defer(move |after_db| async move {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM defer_retention_items WHERE id = ?",
                    )
                    .bind(&item_id)
                    .fetch_one(after_db.pool())
                    .await
                    .map_err(|error| error.to_string())?;
                    if count != 1 {
                        return Err(format!("expected 1 row for {item_id}, got {count}"));
                    }
                    sqlx::query("INSERT INTO after_commit_log (item_id, tag) VALUES (?, ?)")
                        .bind(&item_id)
                        .bind(label)
                        .execute(after_db.pool())
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok::<(), String>(())
                });
                Ok::<(), OrmPublicError>(())
            })
        })
        .await
        .unwrap_or_else(|error| panic!("{label} StateMachine transaction failed: {error:?}"));

        assert!(
            errors.take().is_empty(),
            "{label} after-commit action reported an error on 1-connection in-memory pool"
        );
        let logged: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM after_commit_log WHERE item_id = ? AND tag = ?",
        )
        .bind(&expected_id)
        .bind(label)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(logged, 1, "{label} after-commit write must persist");
    }

    // 2. 1-connection file pools in both WAL and DELETE journal modes.
    for (label, journal_mode) in [
        ("file-wal", SqliteJournalMode::Wal),
        ("file-delete", SqliteJournalMode::Delete),
    ] {
        let path = std::env::temp_dir().join(format!(
            "graphql-orm-sm-defer-{label}-{}.sqlite3",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true)
                    .journal_mode(journal_mode)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(15)),
            )
            .await
            .unwrap();
        let mut db = Database::<SqliteBackend>::new(pool);
        init_after_commit_tables(db.pool()).await;
        let errors = ErrorCollector::default();
        db.set_post_commit_error_handler(errors.clone());
        let item_id = graphql_orm::uuid::Uuid::new_v4().to_string();
        let expected_id = item_id.clone();

        db.transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.execute(
                    "INSERT INTO defer_retention_items (id, note) VALUES (?, ?)",
                    &[
                        SqlValue::String(item_id.clone()),
                        SqlValue::String(label.to_string()),
                    ],
                )
                .await
                .map_err(OrmPublicError::from)?;
                tx.defer(move |after_db| async move {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM defer_retention_items WHERE id = ?",
                    )
                    .bind(&item_id)
                    .fetch_one(after_db.pool())
                    .await
                    .map_err(|error| error.to_string())?;
                    if count != 1 {
                        return Err(format!("expected 1 row for {item_id}, got {count}"));
                    }
                    sqlx::query("INSERT INTO after_commit_log (item_id, tag) VALUES (?, ?)")
                        .bind(&item_id)
                        .bind(label)
                        .execute(after_db.pool())
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok::<(), String>(())
                });
                Ok::<(), OrmPublicError>(())
            })
        })
        .await
        .unwrap_or_else(|error| panic!("{label} StateMachine transaction failed: {error:?}"));

        assert!(
            errors.take().is_empty(),
            "{label} after-commit action reported an error on 1-connection file pool"
        );
        let logged: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM after_commit_log WHERE item_id = ? AND tag = ?",
        )
        .bind(&expected_id)
        .bind(label)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(logged, 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
        let _ = std::fs::remove_file(format!("{}-journal", path.display()));
    }

    // 3. 8 parallel StateMachine transactions on a 4-connection pool, each with an after-commit
    //    action that reads and writes through `Database`.
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-sm-defer-parallel-{}.sqlite3",
        graphql_orm::uuid::Uuid::new_v4().simple()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let pool = SqlitePoolOptions::new()
        .min_connections(4)
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(15)),
        )
        .await
        .unwrap();
    let mut db = Database::<SqliteBackend>::new(pool);
    init_after_commit_tables(db.pool()).await;
    let errors = ErrorCollector::default();
    db.set_post_commit_error_handler(errors.clone());

    let start = Arc::new(tokio::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for idx in 0..8usize {
        let task_db = db.clone();
        let start = Arc::clone(&start);
        handles.push(tokio::spawn(async move {
            let item_id = format!("sm-par-{idx}");
            start.wait().await;
            task_db
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        tx.execute(
                            "INSERT INTO defer_retention_items (id, note) VALUES (?, 'par')",
                            &[SqlValue::String(item_id.clone())],
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.defer(move |after_db| async move {
                            let count: i64 = sqlx::query_scalar(
                                "SELECT COUNT(*) FROM defer_retention_items WHERE id = ?",
                            )
                            .bind(&item_id)
                            .fetch_one(after_db.pool())
                            .await
                            .map_err(|error| error.to_string())?;
                            if count != 1 {
                                return Err(format!("expected committed row {item_id}"));
                            }
                            sqlx::query(
                                "INSERT INTO after_commit_log (item_id, tag) VALUES (?, 'parallel')",
                            )
                            .bind(&item_id)
                            .execute(after_db.pool())
                            .await
                            .map_err(|error| error.to_string())?;
                            Ok::<(), String>(())
                        });
                        Ok::<(), OrmPublicError>(())
                    })
                })
                .await
                .unwrap_or_else(|error| panic!("parallel StateMachine tx {idx} failed: {error:?}"));
        }));
    }
    for handle in handles {
        handle.await.unwrap();
    }
    let reported = errors.take();
    assert!(
        reported.is_empty(),
        "parallel StateMachine after-commit actions reported errors: {reported:?}"
    );
    let logged: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM after_commit_log WHERE tag = 'parallel'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(logged, 8);

    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    let _ = std::fs::remove_file(format!("{}-journal", path.display()));
}

/// `Database::retention_transaction` must likewise release its pooled SQLite write lease before
/// emitting events and awaiting deferred after-commit actions registered by hooks.
#[tokio::test]
async fn sqlite_retention_transaction_releases_lease_before_after_commit_actions() {
    // 1. 1-connection in-memory pools: `connect_sqlite` and caller-built `Database::new`.
    let mem_connect = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let raw_mem_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .test_before_acquire(false)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .unwrap()
                .foreign_keys(true),
        )
        .await
        .unwrap();
    let mem_raw = Database::<SqliteBackend>::new(raw_mem_pool);

    for (label, mut db) in [
        ("retention-connect-mem", mem_connect),
        ("retention-raw-mem", mem_raw),
    ] {
        init_after_commit_tables(db.pool()).await;
        let errors = ErrorCollector::default();
        db.set_post_commit_error_handler(errors.clone());
        db.set_mutation_hook(DeferReadWriteHook { tag: label });

        let created = db
            .retention_transaction(|maintenance| {
                Box::pin(async move {
                    maintenance
                        .insert::<DeferRetentionItem>(CreateDeferRetentionItemInput {
                            note: label.to_string(),
                        })
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .unwrap_or_else(|error| panic!("{label} retention_transaction failed: {error:?}"));

        assert!(
            errors.take().is_empty(),
            "{label} after-commit action reported an error on 1-connection in-memory pool"
        );
        let logged: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM after_commit_log WHERE item_id = ? AND tag = ?",
        )
        .bind(created.id.to_string())
        .bind(label)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(logged, 1);
    }

    // 2. 1-connection file pools in both WAL and DELETE modes.
    for (label, journal_mode) in [
        ("retention-file-wal", SqliteJournalMode::Wal),
        ("retention-file-delete", SqliteJournalMode::Delete),
    ] {
        let path = std::env::temp_dir().join(format!(
            "graphql-orm-ret-defer-{label}-{}.sqlite3",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true)
                    .journal_mode(journal_mode)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(15)),
            )
            .await
            .unwrap();
        let mut db = Database::<SqliteBackend>::new(pool);
        init_after_commit_tables(db.pool()).await;
        let errors = ErrorCollector::default();
        db.set_post_commit_error_handler(errors.clone());
        db.set_mutation_hook(DeferReadWriteHook { tag: label });

        let created = db
            .retention_transaction(|maintenance| {
                Box::pin(async move {
                    maintenance
                        .insert::<DeferRetentionItem>(CreateDeferRetentionItemInput {
                            note: label.to_string(),
                        })
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .unwrap_or_else(|error| panic!("{label} retention_transaction failed: {error:?}"));

        assert!(
            errors.take().is_empty(),
            "{label} after-commit action reported an error on 1-connection file pool"
        );
        let logged: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM after_commit_log WHERE item_id = ? AND tag = ?",
        )
        .bind(created.id.to_string())
        .bind(label)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(logged, 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
        let _ = std::fs::remove_file(format!("{}-journal", path.display()));
    }

    // 3. 8 parallel retention transactions on a 4-connection pool.
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-ret-defer-parallel-{}.sqlite3",
        graphql_orm::uuid::Uuid::new_v4().simple()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let pool = SqlitePoolOptions::new()
        .min_connections(4)
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(15)),
        )
        .await
        .unwrap();
    let mut db = Database::<SqliteBackend>::new(pool);
    init_after_commit_tables(db.pool()).await;
    let errors = ErrorCollector::default();
    db.set_post_commit_error_handler(errors.clone());
    db.set_mutation_hook(DeferReadWriteHook {
        tag: "retention-parallel",
    });

    let start = Arc::new(tokio::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for idx in 0..8usize {
        let task_db = db.clone();
        let start = Arc::clone(&start);
        handles.push(tokio::spawn(async move {
            start.wait().await;
            task_db
                .retention_transaction(move |maintenance| {
                    Box::pin(async move {
                        maintenance
                            .insert::<DeferRetentionItem>(CreateDeferRetentionItemInput {
                                note: format!("ret-par-{idx}"),
                            })
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .unwrap_or_else(|error| panic!("parallel retention tx {idx} failed: {error:?}"));
        }));
    }
    for handle in handles {
        handle.await.unwrap();
    }
    let reported = errors.take();
    assert!(
        reported.is_empty(),
        "parallel retention after-commit actions reported errors: {reported:?}"
    );
    let logged: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM after_commit_log WHERE tag = 'retention-parallel'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(logged, 8);

    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    let _ = std::fs::remove_file(format!("{}-journal", path.display()));
}

/// When SQLite ends a transaction itself via a `RAISE(ROLLBACK)` trigger, `SqliteWriteLease`
/// settles SQLx's stuck transaction depth without closing the sole connection of a caller-built
/// raw `sqlite::memory:` pool, both on normal error return and under poll-by-poll cancellation.
#[tokio::test]
async fn sqlite_state_machine_raise_rollback_preserves_raw_in_memory_database() {
    let mem_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .test_before_acquire(false)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .unwrap()
                .foreign_keys(true),
        )
        .await
        .unwrap();
    let mem_db = Database::<SqliteBackend>::new(mem_pool);
    sqlx::query("CREATE TABLE keep_rows (id INTEGER PRIMARY KEY, label TEXT NOT NULL)")
        .execute(mem_db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO keep_rows (id, label) VALUES (1, 'seed')")
        .execute(mem_db.pool())
        .await
        .unwrap();
    sqlx::query("CREATE TABLE rb_target (id INTEGER PRIMARY KEY)")
        .execute(mem_db.pool())
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER rb_target_trigger BEFORE INSERT ON rb_target \
         BEGIN SELECT RAISE(ROLLBACK, 'trigger rollback'); END",
    )
    .execute(mem_db.pool())
    .await
    .unwrap();

    // 1. Completed transaction hitting `RAISE(ROLLBACK)` settles SQLx's depth counter and keeps
    //    the raw in-memory database intact.
    let err = mem_db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.execute("INSERT INTO rb_target (id) VALUES (1)", &[])
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok::<(), OrmPublicError>(())
            })
        })
        .await
        .expect_err("RAISE(ROLLBACK) trigger must fail the transaction");
    assert!(matches!(
        err,
        TransactionError::Rejected(_) | TransactionError::Failed(_)
    ));

    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM keep_rows")
        .fetch_one(mem_db.pool())
        .await
        .unwrap_or_else(|error| {
            panic!("caller-built sqlite::memory: lost data after RAISE(ROLLBACK): {error}")
        });
    assert_eq!(kept, 1);
    let conn = mem_db.pool().acquire().await.unwrap();
    assert!(
        !conn.is_in_transaction(),
        "connection must not return with stuck transaction depth after RAISE(ROLLBACK)"
    );
    drop(conn);

    // Subsequent write commits cleanly on the same connection.
    mem_db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.execute(
                    "INSERT INTO keep_rows (id, label) VALUES (2, 'after-rb')",
                    &[],
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok::<(), OrmPublicError>(())
            })
        })
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM keep_rows")
        .fetch_one(mem_db.pool())
        .await
        .unwrap();
    assert_eq!(count, 2);

    // 2. Poll-sweep cancelling a transaction hitting `RAISE(ROLLBACK)` preserves the raw in-memory
    //    database and never returns a connection with stuck transaction depth.
    let mut cancelled = 0usize;
    let mut finished = false;
    for polls in 1..200 {
        let outcome = cancel_after_polls(
            polls,
            mem_db.transaction(TransactionMode::StateMachine, |tx| {
                Box::pin(async move {
                    tx.execute("INSERT INTO rb_target (id) VALUES (2)", &[])
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok::<(), OrmPublicError>(())
                })
            }),
        )
        .await;
        let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM keep_rows")
            .fetch_one(mem_db.pool())
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "caller-built sqlite::memory: lost data on RAISE(ROLLBACK) cancel sweep at poll {polls}: {error}"
                )
            });
        assert_eq!(kept, 2);
        let mut conn = mem_db.pool().acquire().await.unwrap();
        assert!(
            !conn.is_in_transaction(),
            "connection returned with stuck transaction depth at poll {polls}"
        );
        let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
        tx.rollback().await.unwrap();
        drop(conn);

        match outcome {
            PollOutcome::Cancelled => cancelled += 1,
            PollOutcome::Finished(result) => {
                result.expect_err("RAISE(ROLLBACK) must fail");
                finished = true;
                break;
            }
        }
    }
    assert!(finished && cancelled >= 1);
}

/// When `Database::retention_transaction` fails during its post-`BEGIN IMMEDIATE` setup step
/// (`clear_retention_context`), it must finish `ROLLBACK` before returning the error so another
/// connection with zero `busy_timeout` can immediately acquire the write lock in DELETE mode.
#[tokio::test]
async fn sqlite_retention_transaction_setup_failure_finishes_rollback_before_returning() {
    let target = LockFileDb::open("retention-setup-fail", 2, SqliteJournalMode::Delete).await;
    let url = format!("sqlite://{}?mode=rwc", target.path.display());
    let zero_timeout_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(false)
                .journal_mode(SqliteJournalMode::Delete)
                .foreign_keys(true)
                .busy_timeout(Duration::ZERO),
        )
        .await
        .unwrap();

    // `__graphql_orm_retention_context` intentionally does not exist, so `clear_retention_context`
    // fails during `retention_transaction` setup after `BEGIN IMMEDIATE`.
    for round in 0..100 {
        let err = target
            .db
            .retention_transaction(|_| Box::pin(async { Ok::<(), OrmPublicError>(()) }))
            .await
            .expect_err("missing retention context table must fail setup");
        assert!(
            matches!(err, TransactionError::Failed(_)),
            "round {round}: expected Failed setup error, got {err:?}"
        );

        let tx = zero_timeout_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap_or_else(|busy| {
                panic!(
                    "round {round}: zero-timeout probe hit SQLITE_BUSY after retention setup failure \
                     (rollback was not awaited before returning): {busy}"
                )
            });
        tx.rollback().await.unwrap();
    }
}

/// Cancelling a `StateMachine` transaction during `settle()` after `RAISE(ROLLBACK)` must not
/// leave SQLx's worker ignoring the next dropped transaction's rollback on that connection.
///
/// Sweeps every cancellation point on a 1-connection file pool; after each point, drops an
/// uncommitted plain transaction, executes an ordinary `Database::transaction(Default)` write,
/// closes the pool, and verifies on a second connection that the dropped row is gone, the
/// committed row is durable, and the write lock was never leaked.
#[tokio::test]
async fn sqlite_cancelled_settle_after_raise_rollback_never_skips_next_dropped_rollback() {
    for round in 0..5 {
        let mut cancelled = 0usize;
        let mut finished = false;
        for polls in 1..200 {
            let path = std::env::temp_dir().join(format!(
                "graphql-orm-settle-cancel-r3-{round}-{polls}-{}.sqlite3",
                graphql_orm::uuid::Uuid::new_v4().simple()
            ));
            let url = format!("sqlite://{}?mode=rwc", path.display());
            let opts = SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_millis(300));
            let pool = SqlitePoolOptions::new()
                .min_connections(1)
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(4))
                .connect_with(opts.clone())
                .await
                .unwrap();
            let db = Database::<SqliteBackend>::new(pool);

            for ddl in [
                "CREATE TABLE settle_rows (id INTEGER PRIMARY KEY)",
                "CREATE TABLE settle_boom (id INTEGER PRIMARY KEY)",
                "CREATE TRIGGER settle_boom_rb BEFORE INSERT ON settle_boom \
                 BEGIN SELECT RAISE(ROLLBACK, 'boom'); END",
            ] {
                sqlx::query(ddl).execute(db.pool()).await.unwrap();
            }

            let outcome = cancel_after_polls(
                polls,
                db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        tx.execute("INSERT INTO settle_boom (id) VALUES (1)", &[])
                            .await
                            .map_err(OrmPublicError::from)?;
                        Ok::<(), OrmPublicError>(())
                    })
                }),
            )
            .await;

            // 1. A subsequent plain transaction dropped without committing must roll back.
            {
                let mut tx = db.pool().begin().await.unwrap();
                sqlx::query("INSERT INTO settle_rows (id) VALUES (77)")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            let leaked_dropped_row: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM settle_rows WHERE id = 77")
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            let pooled_in_tx = db.pool().acquire().await.unwrap().is_in_transaction();

            // 2. An ordinary committed write must actually commit (not release a savepoint inside
            //    a leaked outer transaction) and remain durable after the pool closes.
            db.transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.execute("INSERT INTO settle_rows (id) VALUES (88)", &[])
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok::<(), OrmPublicError>(())
                })
            })
            .await
            .unwrap();

            let other = SqlitePoolOptions::new()
                .min_connections(1)
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(4))
                .connect_with(opts)
                .await
                .unwrap();
            let visible_before_close: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM settle_rows WHERE id = 88")
                    .fetch_one(&other)
                    .await
                    .unwrap();
            let lock_free = match other.begin_with("BEGIN IMMEDIATE").await {
                Ok(tx) => {
                    tx.rollback().await.unwrap();
                    true
                }
                Err(_) => false,
            };
            db.pool().close().await;
            let durable_after_close: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM settle_rows WHERE id = 88")
                    .fetch_one(&other)
                    .await
                    .unwrap();
            other.close().await;

            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(format!("{}-wal", path.display()));
            let _ = std::fs::remove_file(format!("{}-shm", path.display()));
            let _ = std::fs::remove_file(format!("{}-journal", path.display()));

            assert_eq!(
                leaked_dropped_row, 0,
                "round {round} poll {polls}: dropped plain transaction stayed open instead of rolling back"
            );
            assert!(
                !pooled_in_tx,
                "round {round} poll {polls}: pooled connection remained in a transaction after dropped plain tx"
            );
            assert_eq!(
                visible_before_close, 1,
                "round {round} poll {polls}: committed write was not visible to another connection"
            );
            assert!(
                lock_free,
                "round {round} poll {polls}: write lock remained held after ordinary transaction committed"
            );
            assert_eq!(
                durable_after_close, 1,
                "round {round} poll {polls}: committed write vanished after pool close"
            );

            match outcome {
                PollOutcome::Cancelled => cancelled += 1,
                PollOutcome::Finished(result) => {
                    result.expect_err("RAISE(ROLLBACK) trigger must fail the transaction");
                    finished = true;
                    break;
                }
            }
        }
        assert!(
            finished && cancelled >= 1,
            "round {round}: settle cancellation sweep finished={finished} cancelled={cancelled}"
        );
    }
}
