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
    let mut finished = false;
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
                finished = true;
                break;
            }
        }
    }
    assert!(
        finished,
        "clear poll sweep did not reach completion within 100 polls"
    );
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

/// When `clear_restore_target`'s `COMMIT` fails with `SQLITE_BUSY` (for example in `DELETE`
/// journal mode while a reader holds a shared lock), SQLx rolls the transaction back cleanly;
/// the ping/depth probe keeps the same pooled connection open and re-enables
/// `PRAGMA foreign_keys = ON`.
#[tokio::test]
async fn busy_commit_in_clear_restore_target_keeps_connection_and_reenables_foreign_keys() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("clear-busy-commit.sqlite3");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let base_options = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Delete)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.clone().busy_timeout(Duration::from_millis(50)))
        .await
        .unwrap();
    let reader_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.busy_timeout(Duration::from_secs(5)))
        .await
        .unwrap();

    for ddl in [
        "CREATE TABLE clear_lock_aa_parents (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_zz_children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES clear_lock_aa_parents(id), label TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    let parent_id = Uuid::new_v4().to_string();
    let child_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, 'p')")
        .bind(&parent_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO clear_lock_zz_children (id, parent_id, label) VALUES (?1, ?2, 'c')")
        .bind(&child_id)
        .bind(&parent_id)
        .execute(&pool)
        .await
        .unwrap();

    // Connection-local TEMP table: survives only if the exact same pooled connection is kept.
    sqlx::query("CREATE TEMP TABLE clear_busy_commit_marker (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO temp.clear_busy_commit_marker (id) VALUES (1)")
        .execute(&pool)
        .await
        .unwrap();

    // Hold a shared read lock in DELETE mode: lets BEGIN IMMEDIATE + DELETE run, then blocks COMMIT.
    let mut reader = reader_pool.acquire().await.unwrap();
    sqlx::query("BEGIN").execute(&mut *reader).await.unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_aa_parents")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    assert_eq!(seen, 1);

    let db = Arc::new(Database::<SqliteBackend>::new(pool.clone()));
    let adapter = OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    );
    let err = adapter
        .clear_restore_target()
        .await
        .expect_err("shared read lock in DELETE mode must fail COMMIT with SQLITE_BUSY");
    assert!(
        err.to_string().contains("commit") || format!("{err:?}").contains("locked"),
        "expected commit busy failure, got: {err:?}"
    );

    sqlx::query("ROLLBACK").execute(&mut *reader).await.unwrap();
    drop(reader);

    let marker_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM temp.clear_busy_commit_marker")
        .fetch_one(&pool)
        .await
        .unwrap_or_else(|error| {
            panic!("busy COMMIT in clear_restore_target closed the pooled connection: {error}");
        });
    assert_eq!(marker_rows, 1);

    let mut conn = pool.acquire().await.unwrap();
    assert!(!conn.is_in_transaction());
    let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(
        fk_enabled, 1,
        "foreign keys must be re-enabled after a busy COMMIT in clear_restore_target"
    );
    let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
    tx.rollback().await.unwrap();
    drop(conn);

    // Rows must remain intact after the failed commit rolled back.
    let parents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_aa_parents")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(parents, 1);

    reader_pool.close().await;
    pool.close().await;
}

/// Place a non-empty directory at `<db>-journal` so SQLite's hot-journal recovery fails with an
/// I/O / open error (`EISDIR`) even when running as root (where `chmod 0555` is ignored), making
/// SQLite end the read transaction itself while SQLx's transaction depth stays at 1. Removing the
/// directory restores the database cleanly and `TempDir` removes it even if the test panics.
fn install_undeletable_hot_journal_dir(db_path: &std::path::Path) -> std::path::PathBuf {
    let journal_path = std::path::PathBuf::from(format!("{}-journal", db_path.display()));
    std::fs::create_dir(&journal_path).unwrap();
    std::fs::write(journal_path.join("block"), b"hot-journal-blocker").unwrap();
    journal_path
}

async fn wait_for_connection_settled(pool: &sqlx::SqlitePool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while pool.num_idle() == 0 && pool.size() > 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for dropped preflight connection to settle"
        );
        tokio::task::yield_now().await;
    }
}

/// If a read I/O error makes SQLite end `restore_target_is_empty`'s read transaction on its own,
/// the explicit `ROLLBACK` fails and SQLx's transaction depth stays at 1. `restore_target_is_empty`
/// must return the original error and close the stuck connection rather than returning it to the
/// pool. Works both as a normal user and as root, and cleans up its temp directory on failure.
#[tokio::test]
async fn restore_target_is_empty_discards_stuck_connection_after_read_io_error() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("empty-ioerr.sqlite3");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let options = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Delete)
        .pragma("cache_size", "1")
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();

    for ddl in [
        "CREATE TABLE clear_lock_aa_parents (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_zz_children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES clear_lock_aa_parents(id), label TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    let padding = "x".repeat(400);
    let mut seed = pool.begin().await.unwrap();
    for i in 0..200_u32 {
        sqlx::query("INSERT INTO clear_lock_aa_parents (id, label) VALUES (?1, ?2)")
            .bind(format!("p-{i:04}"))
            .bind(format!("label-{i:04}-{padding}"))
            .execute(&mut *seed)
            .await
            .unwrap();
    }
    seed.commit().await.unwrap();

    let saved_bytes = std::fs::read(&db_path).unwrap();
    let journal_path = install_undeletable_hot_journal_dir(&db_path);

    let db = Arc::new(Database::<SqliteBackend>::new(pool.clone()));
    let adapter = OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    );
    let err = graphql_orm_backup::GraphqlOrmBackupAdapter::restore_target_is_empty(&adapter)
        .await
        .expect_err("undeletable hot journal directory must fail restore_target_is_empty");
    assert!(
        err.to_string().contains("clear_lock_aa_parents"),
        "expected original emptiness-check error, got: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&journal_path);
    std::fs::write(&db_path, &saved_bytes).unwrap();

    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !conn.is_in_transaction(),
        "restore_target_is_empty returned a connection with stuck transaction depth after I/O error"
    );
    let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
    tx.rollback().await.unwrap();
    drop(conn);

    pool.close().await;
}

/// Dropping `restore_target_is_empty` at any poll point must:
/// 1. Preserve a caller-built raw single-connection `sqlite::memory:` database (`Database::new`),
///    including when cancelled during `BEGIN`.
/// 2. Probe and close a connection whose SQLx transaction depth is stuck at 1 after a read I/O
///    error instead of returning it to the pool.
#[tokio::test]
async fn cancelled_restore_target_is_empty_poll_sweep_preserves_in_memory_and_discards_stuck_io_error()
 {
    // Part 1: Raw single-connection `sqlite::memory:` pool survives cancellation at every poll.
    let raw_opts = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .test_before_acquire(false)
        .connect_with(raw_opts)
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE keep_outside_preflight (id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
        "INSERT INTO keep_outside_preflight (id, note) VALUES (1, 'survives')",
        "CREATE TABLE clear_lock_aa_parents (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_zz_children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES clear_lock_aa_parents(id), label TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&raw_pool).await.unwrap();
    }
    let mem_db = Arc::new(Database::<SqliteBackend>::new(raw_pool.clone()));
    let mem_adapter = OrmBackupAdapter::new(
        Arc::clone(&mem_db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    );
    for round in 0..40 {
        let mut finished = false;
        let mut cancelled = 0usize;
        for polls in 1..100 {
            match (CancelAfterPolls {
                future: Box::pin(
                    graphql_orm_backup::GraphqlOrmBackupAdapter::restore_target_is_empty(
                        &mem_adapter,
                    ),
                ),
                remaining: polls,
            })
            .await
            {
                PollOutcome::Cancelled => {
                    cancelled += 1;
                    let note: String =
                        sqlx::query_scalar("SELECT note FROM keep_outside_preflight WHERE id = 1")
                            .fetch_one(&raw_pool)
                            .await
                            .unwrap_or_else(|error| {
                                panic!(
                                    "cancelled restore_target_is_empty erased raw in-memory db (round {round}, poll {polls}): {error}"
                                )
                            });
                    assert_eq!(note, "survives");
                    let conn = raw_pool.acquire().await.unwrap();
                    assert!(!conn.is_in_transaction());
                    drop(conn);
                }
                PollOutcome::Finished(result) => {
                    assert!(result.unwrap());
                    finished = true;
                    break;
                }
            }
        }
        assert!(
            finished && cancelled >= 1,
            "in-memory preflight sweep (round {round}) finished={finished} cancelled={cancelled}"
        );
    }
    raw_pool.close().await;

    // Part 2: Poll sweep in the I/O-error setup exercises `PreflightState::Begun` drop cleanup.
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("empty-ioerr-sweep.sqlite3");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let options = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Delete)
        .pragma("cache_size", "1")
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE clear_lock_aa_parents (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE clear_lock_zz_children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL REFERENCES clear_lock_aa_parents(id), label TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    let db = Arc::new(Database::<SqliteBackend>::new(pool.clone()));
    let adapter = OrmBackupAdapter::new(
        Arc::clone(&db),
        vec![ClearLockParent::metadata(), ClearLockChild::metadata()],
    );

    let mut finished = false;
    let mut cancelled = 0usize;
    for polls in 1..100 {
        let journal_path = install_undeletable_hot_journal_dir(&db_path);
        let outcome = CancelAfterPolls {
            future: Box::pin(
                graphql_orm_backup::GraphqlOrmBackupAdapter::restore_target_is_empty(&adapter),
            ),
            remaining: polls,
        }
        .await;
        // Wait until the dropped probe task finishes (connection idle or closed) before removing
        // the broken journal directory so the pool never opens a replacement on broken files.
        wait_for_connection_settled(&pool).await;
        let _ = std::fs::remove_dir_all(&journal_path);

        let mut conn = pool.acquire().await.unwrap();
        assert!(
            !conn.is_in_transaction(),
            "cancelled restore_target_is_empty (poll {polls}) returned a stuck connection after I/O error"
        );
        let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
        tx.rollback().await.unwrap();
        drop(conn);

        match outcome {
            PollOutcome::Cancelled => {
                cancelled += 1;
            }
            PollOutcome::Finished(result) => {
                let err = result.expect_err("hot journal directory must fail preflight");
                assert!(
                    err.to_string().contains("clear_lock_aa_parents"),
                    "expected original emptiness-check error, got: {err:?}"
                );
                finished = true;
                break;
            }
        }
    }
    assert!(
        finished && cancelled >= 1,
        "I/O-error preflight poll sweep finished={finished} cancelled={cancelled}"
    );
    pool.close().await;
}
