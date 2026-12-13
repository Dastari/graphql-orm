//! SQLite locking, rollback, and cancellation contracts for `OrmBackupAdapter::clear_restore_target`.

#![cfg(not(windows))]

use std::str::FromStr;
use std::sync::Arc;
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

/// When the first table cleared is empty (or read by a trigger) and a later table has rows,
/// `clear_restore_target` must still take its write lock at transaction start (`BEGIN IMMEDIATE`)
/// so it waits for the busy timeout instead of failing immediately with `database is locked`.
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
    // Leave clear_lock_zz_children empty with a delete trigger so SQLite scans the empty table
    // (taking a SHARED lock) instead of using the truncate optimization. With a deferred BEGIN,
    // the next DELETE on clear_lock_aa_parents then tries to upgrade SHARED -> RESERVED while
    // `holder` holds the write lock and fails immediately with SQLITE_BUSY.
    sqlx::query(
        "CREATE TRIGGER observe_child_delete BEFORE DELETE ON clear_lock_zz_children \
         BEGIN SELECT 1; END",
    )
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

/// Cancelling `clear_restore_target` while it waits on a write lock after suspending foreign keys
/// must discard the connection rather than returning it to the pool with `foreign_keys = OFF`.
#[tokio::test]
async fn cancelled_clear_restore_target_does_not_leak_disabled_foreign_keys() {
    let dir = TempDir::new().unwrap();
    let (db, holder_pool, _zero) = open_sqlite_file(&dir, "clear-cancel-fk", 1).await;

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
    let task = tokio::spawn(async move {
        let _ = clear_adapter.clear_restore_target().await;
    });

    wait_for_pool_busy(db.pool()).await;
    // Wait briefly so PRAGMA foreign_keys = OFF has executed and the task is blocked on the lock.
    tokio::time::sleep(Duration::from_millis(50)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    holder.commit().await.unwrap();

    let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(
        fk_enabled, 1,
        "cancelled clear_restore_target returned a connection with PRAGMA foreign_keys = OFF"
    );
}

/// A failed `clear_restore_target` (including a `RAISE(ROLLBACK, ...)` trigger that causes the
/// explicit rollback to fail) preserves the original error, re-enables or discards the connection
/// with foreign keys intact, and releases the write lock before returning.
#[tokio::test]
async fn failed_clear_restore_target_preserves_original_error_and_releases_lock() {
    let dir = TempDir::new().unwrap();
    let (db, _holder_pool, zero_timeout) = open_sqlite_file(&dir, "clear-fail", 2).await;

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
    let mut probe = zero_timeout.acquire().await.unwrap();
    let tx = probe
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("write lock must be released before clear_restore_target returns Err");
    tx.rollback().await.unwrap();

    // Child delete was rolled back, and foreign keys remain enabled on pooled connections.
    let child_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clear_lock_zz_children")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(child_count, 1);
    let fk_enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(fk_enabled, 1);
}
