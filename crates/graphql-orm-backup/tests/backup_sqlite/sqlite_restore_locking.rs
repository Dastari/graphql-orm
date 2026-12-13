//! SQLite locking, rollback, and cancellation contracts for `OrmBackupAdapter::clear_restore_target`.

#![cfg(not(windows))]

use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use graphql_orm::graphql::orm::Entity;
use graphql_orm::prelude::{Database, GraphQLSchemaEntity, SqliteBackend};
use graphql_orm::sqlx::{
    self, Connection as _, Row,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use graphql_orm_backup::OrmBackupAdapter;
use tempfile::TempDir;
use uuid::Uuid;

#[derive(Clone, Debug, GraphQLSchemaEntity)]
#[graphql_entity(table = "clear_lock_aa_parents", plural = "ClearLockParents")]
#[allow(dead_code)]
struct ClearLockParent {
    #[primary_key]
    id: Uuid,
    label: String,
}

#[derive(Clone, Debug, GraphQLSchemaEntity)]
#[graphql_entity(table = "clear_lock_zz_children", plural = "ClearLockChildren")]
#[allow(dead_code)]
struct ClearLockChild {
    #[primary_key]
    id: Uuid,
    parent_id: Uuid,
    label: String,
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

async fn open_sqlite_file(
    dir: &TempDir,
    name: &str,
    max_connections: u32,
) -> (
    Arc<Database<SqliteBackend>>,
    sqlx::SqlitePool,
    sqlx::SqlitePool,
) {
    let path = dir.path().join(format!("{name}.sqlite3"));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(15));
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(max_connections)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let holder = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let zero_timeout = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(opts.busy_timeout(Duration::ZERO))
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE clear_lock_aa_parents (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_zz_children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES clear_lock_aa_parents(id), label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_scratch (id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    (
        Arc::new(Database::<SqliteBackend>::new(pool)),
        holder,
        zero_timeout,
    )
}

async fn wait_for_pool_busy(pool: &sqlx::SqlitePool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while pool.num_idle() > 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for clear_restore_target to acquire its pool connection"
        );
        tokio::task::yield_now().await;
    }
}

/// Verifies `clear_restore_target` takes its write lock up front (`BEGIN IMMEDIATE`), waits for
/// a concurrent writer up to `busy_timeout`, and clears every target table once the writer
/// commits. (SQLite `DELETE` already took a write lock on the first statement under deferred
/// `BEGIN`; `BEGIN IMMEDIATE` makes the write-lock acquisition explicit at transaction start.)
#[tokio::test]
async fn clear_restore_target_waits_for_concurrent_writer_lock() {
    let dir = TempDir::new().unwrap();
    let (db, holder_pool, _zero) = open_sqlite_file(&dir, "clear-concurrent", 1).await;

    let parent_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, 'kept')")
        .bind(&parent_id)
        .execute(db.pool())
        .await
        .unwrap();

    let mut holder = holder_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO clear_lock_scratch (id, note) VALUES (1, 'holding')")
        .execute(&mut *holder)
        .await
        .unwrap();

    let adapter = Arc::new(OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    ));
    let clear_adapter = Arc::clone(&adapter);
    let mut clear_task = tokio::spawn(async move { clear_adapter.clear_restore_target().await });

    wait_for_pool_busy(db.pool()).await;

    let finished_early = tokio::select! {
        res = &mut clear_task => Some(res.unwrap()),
        _ = tokio::time::sleep(Duration::from_millis(100)) => None,
    };
    if let Some(res) = finished_early {
        let _ = holder.rollback().await;
        panic!("clear_restore_target finished while write lock was held: {res:?}");
    }

    holder.commit().await.unwrap();
    clear_task.await.unwrap().unwrap();

    let remaining: i64 = sqlx::query("SELECT COUNT(*) FROM clear_lock_aa_parents")
        .fetch_one(db.pool())
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(remaining, 0);
}

/// Dropping `clear_restore_target` at any poll point on a single-connection pool must discard
/// the connection rather than returning it with `PRAGMA foreign_keys = OFF` or an open
/// transaction.
#[tokio::test]
async fn cancelled_clear_restore_target_poll_sweep_preserves_foreign_keys_and_clean_pool() {
    let dir = TempDir::new().unwrap();
    let (db, _holder_pool, _zero) = open_sqlite_file(&dir, "clear-cancel-sweep", 1).await;
    let adapter = Arc::new(OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    ));

    let parent_id = Uuid::new_v4().to_string();
    let child_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, 'kept')")
        .bind(&parent_id)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO clear_lock_zz_children (id, parent_id, label) VALUES (?1, ?2, 'kept')",
    )
    .bind(&child_id)
    .bind(&parent_id)
    .execute(db.pool())
    .await
    .unwrap();

    let mut cancelled_points = 0usize;
    for polls in 1..100 {
        let clear_adapter = Arc::clone(&adapter);
        let outcome = CancelAfterPolls {
            future: Box::pin(async move { clear_adapter.clear_restore_target().await }),
            remaining: polls,
        }
        .await;

        let mut conn = db.pool().acquire().await.unwrap();
        assert!(
            !conn.is_in_transaction(),
            "clear poll {polls}: connection returned inside a transaction"
        );
        let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(
            fk_enabled, 1,
            "clear poll {polls}: cancelled clear_restore_target leaked PRAGMA foreign_keys = OFF"
        );
        let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
        tx.rollback().await.unwrap();
        drop(conn);

        match outcome {
            PollOutcome::Cancelled => {
                cancelled_points += 1;
                let parents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_aa_parents")
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
                let children: i64 =
                    sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_zz_children")
                        .fetch_one(db.pool())
                        .await
                        .unwrap();
                assert!(
                    (parents, children) == (1, 1) || (parents, children) == (0, 0),
                    "clear poll {polls}: partial clear state ({parents}, {children})"
                );
                if parents == 0 {
                    sqlx::query(
                        "INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, 'kept')",
                    )
                    .bind(&parent_id)
                    .execute(db.pool())
                    .await
                    .unwrap();
                    sqlx::query(
                        "INSERT INTO clear_lock_zz_children (id, parent_id, label) VALUES (?1, ?2, 'kept')",
                    )
                    .bind(&child_id)
                    .bind(&parent_id)
                    .execute(db.pool())
                    .await
                    .unwrap();
                }
            }
            PollOutcome::Finished(result) => {
                result.unwrap();
                break;
            }
        }
    }
    assert!(
        cancelled_points >= 2,
        "clear poll sweep only observed {cancelled_points} cancellation points"
    );
}

/// A failed `clear_restore_target` (including a `RAISE(ROLLBACK, ...)` trigger that causes the
/// explicit rollback to fail) preserves the original error, discards the stuck connection, keeps
/// foreign keys enabled on pooled connections, and releases the write lock before returning.
#[tokio::test]
async fn failed_clear_restore_target_preserves_original_error_and_releases_lock() {
    let dir = TempDir::new().unwrap();
    let (db, _holder_pool, zero_timeout) = open_sqlite_file(&dir, "clear-fail", 1).await;

    let parent_id = Uuid::new_v4().to_string();
    let child_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, 'p')")
        .bind(&parent_id)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO clear_lock_zz_children (id, parent_id, label) VALUES (?1, ?2, 'c')")
        .bind(&child_id)
        .bind(&parent_id)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER block_parent_clear BEFORE DELETE ON clear_lock_aa_parents \
         BEGIN SELECT RAISE(ROLLBACK, 'forced clear rollback'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let mut probe = zero_timeout.acquire().await.unwrap();
    sqlx::query("SELECT 1").execute(&mut *probe).await.unwrap();

    let adapter = OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    );
    let err = adapter.clear_restore_target().await.unwrap_err();
    assert!(
        err.to_string().contains("clear_lock_aa_parents")
            || format!("{err:?}").contains("forced clear rollback"),
        "expected original clear failure, got: {err:?}"
    );
    let tx = probe
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("write lock must be released before clear_restore_target returns Err");
    tx.rollback().await.unwrap();

    // Child delete was rolled back, foreign keys remain enabled, and the sole connection is clean.
    let child_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_zz_children")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(child_count, 1);
    let mut conn = db.pool().acquire().await.unwrap();
    assert!(!conn.is_in_transaction());
    let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(fk_enabled, 1);
}

/// On a caller-built raw single-connection `sqlite::memory:` pool (`Database::new(pool)`), a
/// refused `clear_restore_target` that rolls back cleanly (such as `RAISE(ABORT, ...)`) must keep
/// the connection open—preserving the in-memory database and unrelated tables—and restore
/// `PRAGMA foreign_keys = ON`.
#[tokio::test]
async fn raw_in_memory_refused_clear_restore_target_preserves_database_and_foreign_keys() {
    let raw_opts = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(raw_opts)
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE keep_outside_clear (id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
        "INSERT INTO keep_outside_clear (id, note) VALUES (1, 'survives')",
        "CREATE TABLE clear_lock_aa_parents (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_zz_children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES clear_lock_aa_parents(id), label TEXT NOT NULL)",
        "CREATE TRIGGER abort_parent_clear BEFORE DELETE ON clear_lock_aa_parents BEGIN SELECT RAISE(ABORT, 'refused clear'); END",
    ] {
        sqlx::query(ddl).execute(&raw_pool).await.unwrap();
    }
    let parent_id = Uuid::new_v4().to_string();
    let child_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, 'p')")
        .bind(&parent_id)
        .execute(&raw_pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO clear_lock_zz_children (id, parent_id, label) VALUES (?1, ?2, 'c')")
        .bind(&child_id)
        .bind(&parent_id)
        .execute(&raw_pool)
        .await
        .unwrap();

    let db = Arc::new(Database::<SqliteBackend>::new(raw_pool));
    let adapter = OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    );
    let err = adapter.clear_restore_target().await.unwrap_err();
    assert!(
        err.to_string().contains("clear_lock_aa_parents")
            || format!("{err:?}").contains("refused clear"),
        "expected original clear failure, got: {err:?}"
    );

    let kept: String = sqlx::query_scalar("SELECT note FROM keep_outside_clear WHERE id = 1")
        .fetch_one(db.pool())
        .await
        .expect("refused clear_restore_target must not erase a raw in-memory database");
    assert_eq!(kept, "survives");
    let child_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_zz_children")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(child_count, 1);
    let mut conn = db.pool().acquire().await.unwrap();
    assert!(!conn.is_in_transaction());
    let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(fk_enabled, 1);
}
