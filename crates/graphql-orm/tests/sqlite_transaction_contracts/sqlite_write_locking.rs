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
use std::task::{Context, Poll};
use std::time::Duration;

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
