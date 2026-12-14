//! SQLite restore and import locking, rollback-before-return, cancellation, and dry-run contracts.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::{graphql::orm::*, prelude::*};
use sqlx::{
    Connection as _, Row,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

struct FileDb {
    path: PathBuf,
    db: Database<SqliteBackend>,
    holder_pool: sqlx::SqlitePool,
    zero_timeout_pool: sqlx::SqlitePool,
}

impl Drop for FileDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-journal", self.path.display()));
    }
}

async fn open_file_db_with_options(
    label: &str,
    max_connections: u32,
    journal_mode: SqliteJournalMode,
    cache_size: Option<&str>,
    deferred_fk: bool,
) -> FileDb {
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-restore-lock-{label}-{}.sqlite3",
        graphql_orm::uuid::Uuid::new_v4().simple()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let mut base_options = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(journal_mode)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(15));
    if let Some(cache) = cache_size {
        base_options = base_options.pragma("cache_size", cache.to_string());
    }
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(max_connections)
        .connect_with(base_options.clone())
        .await
        .unwrap();
    let holder_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.clone())
        .await
        .unwrap();
    let zero_timeout_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.busy_timeout(Duration::ZERO))
        .await
        .unwrap();
    let items_ddl = if deferred_fk {
        "CREATE TABLE lock_items (id INTEGER PRIMARY KEY, early_id INTEGER NOT NULL REFERENCES lock_early(id) DEFERRABLE INITIALLY DEFERRED, label TEXT NOT NULL)"
    } else {
        "CREATE TABLE lock_items (id INTEGER PRIMARY KEY, early_id INTEGER NOT NULL REFERENCES lock_early(id), label TEXT NOT NULL)"
    };
    for ddl in [
        "CREATE TABLE lock_early (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        items_ddl,
        "CREATE TABLE lock_scratch (id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    FileDb {
        path,
        db: Database::<SqliteBackend>::new(pool),
        holder_pool,
        zero_timeout_pool,
    }
}

async fn open_file_db(
    label: &str,
    max_connections: u32,
    journal_mode: SqliteJournalMode,
) -> FileDb {
    open_file_db_with_options(label, max_connections, journal_mode, None, false).await
}

fn entities() -> Vec<EntityBackupDescriptor> {
    let col = |name: &str, kind: BackupValueKind| ColumnBackupDescriptor {
        column_name: name.into(),
        rust_field_name: name.into(),
        logical_type: kind,
        decimal: None,
        nullable: false,
        is_primary_key: name == "id",
        is_generated: false,
        backup_policy: ColumnBackupPolicy::Include,
    };
    vec![
        EntityBackupDescriptor {
            entity_name: "LockEarly".into(),
            table_name: "lock_early".into(),
            primary_key_column: "id".into(),
            primary_key_columns: Vec::new(),
            retention_purge: false,
            export_order: 0,
            restore_order: 0,
            columns: vec![
                col("id", BackupValueKind::Integer),
                col("label", BackupValueKind::String),
            ],
            dependencies: Vec::new(),
        },
        EntityBackupDescriptor {
            entity_name: "LockItem".into(),
            table_name: "lock_items".into(),
            primary_key_column: "id".into(),
            primary_key_columns: Vec::new(),
            retention_purge: false,
            export_order: 10,
            restore_order: 10,
            columns: vec![
                col("id", BackupValueKind::Integer),
                col("early_id", BackupValueKind::Integer),
                col("label", BackupValueKind::String),
            ],
            dependencies: vec![EntityDependencyDescriptor {
                entity_name: "LockEarly".into(),
                table_name: "lock_early".into(),
                source_column: "early_id".into(),
                target_column: "id".into(),
                nullable: false,
                on_delete: DeletePolicy::Restrict,
            }],
        },
    ]
}

fn snapshot(entities: &[EntityBackupDescriptor]) -> GraphqlOrmSchemaSnapshot {
    GraphqlOrmSchemaSnapshot {
        backend: format!("{:?}", SqliteBackend::DIALECT),
        migration_version: "sqlite-restore-locking".into(),
        schema_hash: stable_schema_hash(entities),
        entities: entities.to_vec(),
    }
}

fn sample_rows() -> BTreeMap<String, Vec<BackupRow>> {
    let early_values = BTreeMap::from([
        ("id".to_string(), BackupValue::Integer(1)),
        ("label".to_string(), BackupValue::String("alpha".into())),
    ]);
    let item_values = BTreeMap::from([
        ("id".to_string(), BackupValue::Integer(10)),
        ("early_id".to_string(), BackupValue::Integer(1)),
        ("label".to_string(), BackupValue::String("beta".into())),
    ]);
    BTreeMap::from([
        (
            "lock_early".to_string(),
            vec![BackupRow {
                table_name: "lock_early".into(),
                primary_key: "1".into(),
                row_hash: canonical_row_hash("lock_early", &early_values),
                values: early_values,
            }],
        ),
        (
            "lock_items".to_string(),
            vec![BackupRow {
                table_name: "lock_items".into(),
                primary_key: "10".into(),
                row_hash: canonical_row_hash("lock_items", &item_values),
                values: item_values,
            }],
        ),
    ])
}

fn bulk_rows(early_count: i64, label_len: usize) -> BTreeMap<String, Vec<BackupRow>> {
    let padding = "x".repeat(label_len);
    let early_rows = (1..=early_count)
        .map(|id| {
            let values = BTreeMap::from([
                ("id".to_string(), BackupValue::Integer(id)),
                (
                    "label".to_string(),
                    BackupValue::String(format!("row-{id:06}-{padding}")),
                ),
            ]);
            BackupRow {
                table_name: "lock_early".into(),
                primary_key: id.to_string(),
                row_hash: canonical_row_hash("lock_early", &values),
                values,
            }
        })
        .collect();
    let item_values = BTreeMap::from([
        ("id".to_string(), BackupValue::Integer(10)),
        ("early_id".to_string(), BackupValue::Integer(1)),
        ("label".to_string(), BackupValue::String("beta".into())),
    ]);
    BTreeMap::from([
        ("lock_early".to_string(), early_rows),
        (
            "lock_items".to_string(),
            vec![BackupRow {
                table_name: "lock_items".into(),
                primary_key: "10".into(),
                row_hash: canonical_row_hash("lock_items", &item_values),
                values: item_values,
            }],
        ),
    ])
}

async fn count_rows(db: &Database<SqliteBackend>, table: &str) -> i64 {
    sqlx::query(&format!("SELECT COUNT(*) FROM {table}"))
        .fetch_one(db.pool())
        .await
        .unwrap()
        .try_get::<i64, _>(0)
        .unwrap()
}

fn is_sqlite_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db_err| db_err.code())
        .is_some_and(|code| matches!(code.as_ref(), "5" | "261" | "517"))
}

async fn wait_for_pool_busy(pool: &sqlx::SqlitePool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while pool.num_idle() > 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for restore task to acquire its pool connection"
        );
        tokio::task::yield_now().await;
    }
}

async fn open_warm_probe_connection(
    zero_timeout_pool: &sqlx::SqlitePool,
) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
    let mut conn = zero_timeout_pool.acquire().await.unwrap();
    sqlx::query("SELECT 1").execute(&mut *conn).await.unwrap();
    conn
}

async fn assert_write_lock_immediately_available(
    probe: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    context: &str,
) {
    let tx = probe
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap_or_else(|error| {
            panic!("write lock was still held after {context}: {error}");
        });
    tx.rollback().await.unwrap();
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

/// Deterministic zero-sleep reproduction: inside `take_table_rows`, after `restore_backup_rows`
/// has begun its transaction and checked table emptiness, another connection with a zero busy
/// timeout attempts `BEGIN IMMEDIATE`. If restore only started a deferred `BEGIN`, the probe
/// steals the write lock and restore immediately fails with `SQLITE_BUSY` on `INSERT`.
#[tokio::test]
async fn restore_backup_rows_takes_write_lock_before_reading_from_source() {
    struct ProbeLockSource {
        rows: BTreeMap<String, Vec<BackupRow>>,
        probe_pool: sqlx::SqlitePool,
        probe_saw_busy: bool,
        stolen_tx: Option<sqlx::Transaction<'static, sqlx::Sqlite>>,
    }

    impl BackupTableRowSource for ProbeLockSource {
        fn table_names(&self) -> Vec<String> {
            self.rows.keys().cloned().collect()
        }

        async fn take_table_rows(
            &mut self,
            table_name: &str,
        ) -> graphql_orm::Result<Option<Vec<BackupRow>>> {
            if table_name == "lock_early" {
                match self.probe_pool.begin_with("BEGIN IMMEDIATE").await {
                    Err(error) if is_sqlite_busy(&error) => {
                        self.probe_saw_busy = true;
                    }
                    Ok(tx) => {
                        // Keep the stolen lock open so the ensuing INSERT hits SQLITE_BUSY.
                        self.stolen_tx = Some(tx);
                    }
                    Err(other) => return Err(other),
                }
            }
            Ok(self.rows.remove(table_name))
        }
    }

    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = open_file_db("probe-in-source", 2, mode).await;
        let entities = entities();
        let snap = snapshot(&entities);
        let mut source = ProbeLockSource {
            rows: sample_rows(),
            probe_pool: target.zero_timeout_pool.clone(),
            probe_saw_busy: false,
            stolen_tx: None,
        };

        let result = target
            .db
            .restore_backup_rows(&snap, &snap, &mut source, &RestoreContext::empty_database())
            .await;
        if let Some(stolen) = source.stolen_tx.take() {
            let _ = stolen.rollback().await;
        }

        let reports = result.unwrap_or_else(|error| {
            panic!("restore_backup_rows failed in {mode:?} mode: {error}");
        });
        assert!(
            source.probe_saw_busy,
            "restore_backup_rows did not hold the SQLite write lock before taking rows ({mode:?})"
        );
        assert_eq!(reports.len(), 2);
        assert_eq!(count_rows(&target.db, "lock_early").await, 1);
        assert_eq!(count_rows(&target.db, "lock_items").await, 1);
    }
}

/// Another connection holds a write lock when `restore_backup_rows` starts. With `BEGIN IMMEDIATE`,
/// restore waits for the busy timeout and does not enter `take_table_rows` until the writer
/// commits.
#[tokio::test]
async fn restore_backup_rows_waits_for_concurrent_writer_lock() {
    struct SignalSource {
        rows: BTreeMap<String, Vec<BackupRow>>,
        entered: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl BackupTableRowSource for SignalSource {
        fn table_names(&self) -> Vec<String> {
            self.rows.keys().cloned().collect()
        }

        async fn take_table_rows(
            &mut self,
            table_name: &str,
        ) -> graphql_orm::Result<Option<Vec<BackupRow>>> {
            if let Some(tx) = self.entered.take() {
                let _ = tx.send(());
            }
            Ok(self.rows.remove(table_name))
        }
    }

    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = open_file_db("concurrent-restore", 1, mode).await;
        let entities = entities();
        let snap = snapshot(&entities);

        // Hold an active SQLite write lock on a separate connection.
        let mut holder = target
            .holder_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
            .execute(&mut *holder)
            .await
            .unwrap();

        let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
        let restore_db = target.db.clone();
        let restore_snap = snap.clone();
        let mut restore_task = tokio::spawn(async move {
            let mut source = SignalSource {
                rows: sample_rows(),
                entered: Some(entered_tx),
            };
            restore_db
                .restore_backup_rows(
                    &restore_snap,
                    &restore_snap,
                    &mut source,
                    &RestoreContext::empty_database(),
                )
                .await
        });

        wait_for_pool_busy(target.db.pool()).await;

        // If restore started a deferred transaction, it reads and reaches `take_table_rows`
        // while `holder` still owns the write lock, then fails immediately on INSERT.
        // Keeping the lock briefly (50ms << 15s busy_timeout) lets the bug fire while never
        // racing with the 15s busy_timeout once fixed.
        let entered_while_locked = tokio::select! {
            res = &mut entered_rx => res.is_ok(),
            _ = tokio::time::sleep(Duration::from_millis(50)) => false,
        };
        if entered_while_locked {
            // Keep holding until restore fails so we observe the immediate SQLITE_BUSY.
            let restore_res = (&mut restore_task).await.unwrap();
            let _ = holder.rollback().await;
            panic!(
                "restore_backup_rows entered source while write lock was held ({mode:?}): {restore_res:?}"
            );
        }

        holder.commit().await.unwrap();
        let reports = restore_task.await.unwrap().unwrap_or_else(|error| {
            panic!("restore_backup_rows failed after writer committed ({mode:?}): {error}");
        });
        assert_eq!(reports.len(), 2);
        assert_eq!(count_rows(&target.db, "lock_early").await, 1);
        assert_eq!(count_rows(&target.db, "lock_items").await, 1);
    }
}

/// Another connection holds a write lock when `import_table_rows` starts. With `BEGIN IMMEDIATE`,
/// single-table import waits for the busy timeout instead of failing immediately on read-to-write
/// lock upgrade.
#[tokio::test]
async fn import_table_rows_waits_for_concurrent_writer_lock() {
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = open_file_db("concurrent-import", 1, mode).await;
        let entities = entities();
        let rows = sample_rows();

        let mut holder = target
            .holder_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
            .execute(&mut *holder)
            .await
            .unwrap();

        let import_db = target.db.clone();
        let entity = entities[0].clone();
        let early_rows = rows["lock_early"].clone();
        let mut import_task = tokio::spawn(async move {
            import_db
                .import_table_rows(&entity, &early_rows, &RestoreContext::empty_database())
                .await
        });

        wait_for_pool_busy(target.db.pool()).await;

        let finished_early = tokio::select! {
            result = &mut import_task => Some(result.unwrap()),
            _ = tokio::time::sleep(Duration::from_millis(100)) => None,
        };
        if let Some(result) = finished_early {
            let _ = holder.rollback().await;
            panic!(
                "import_table_rows completed while another connection held the write lock ({mode:?}): {result:?}"
            );
        }

        holder.commit().await.unwrap();
        let report = import_task.await.unwrap().unwrap_or_else(|error| {
            panic!("import_table_rows failed after writer committed ({mode:?}): {error}");
        });
        assert_eq!(report.rows_imported, 1);
        assert_eq!(count_rows(&target.db, "lock_early").await, 1);
    }
}

/// A refused restore or import finishes its rollback before returning the error, and a valid
/// restore directly after a refused one succeeds reliably across many iterations.
///
/// Uses DELETE journal mode with a small page cache (`cache_size = 10`), ~3,000 rows with
/// 400-byte labels, and a pre-opened zero-timeout probe connection so an unawaited rollback
/// reliably still holds the write lock when `Err` returns even on an unloaded machine.
#[tokio::test]
async fn valid_restore_directly_after_refused_restores_releases_lock_before_return() {
    let target = open_file_db_with_options(
        "refused-then-valid-delete",
        4,
        SqliteJournalMode::Delete,
        Some("10"),
        false,
    )
    .await;
    let entities = entities();
    let snap = snapshot(&entities);
    let valid_rows = sample_rows();
    let mut probe = open_warm_probe_connection(&target.zero_timeout_pool).await;

    // 1. Single-table import refused on row-hash mismatch after inserting 3,000 rows must finish
    //    its rollback before returning the error.
    let mut bad_hash_rows = bulk_rows(3_000, 400).remove("lock_early").unwrap();
    bad_hash_rows[0].row_hash = "0000000000000000".into();
    let import_err = target
        .db
        .import_table_rows(
            &entities[0],
            &bad_hash_rows,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap_err();
    assert!(import_err.to_string().contains("row hash"), "{import_err}");
    assert_write_lock_immediately_available(&mut probe, "refused import_table_rows").await;
    assert_eq!(count_rows(&target.db, "lock_early").await, 0);

    // 2. Repeated refused-then-valid full restores in DELETE mode with a small page cache.
    let mut invalid_second_table = bulk_rows(3_000, 400);
    {
        let row = &mut invalid_second_table.get_mut("lock_items").unwrap()[0];
        row.values.insert("label".into(), BackupValue::Integer(999));
        row.row_hash = canonical_row_hash(&row.table_name, &row.values);
    }

    for round in 0..8 {
        let mut refused_source = invalid_second_table.clone();
        let err = target
            .db
            .restore_backup_rows(
                &snap,
                &snap,
                &mut refused_source,
                &RestoreContext::empty_database(),
            )
            .await
            .unwrap_err();
        assert!(
            !is_sqlite_busy(&err),
            "delete round {round} refused restore hit SQLITE_BUSY: {err}"
        );
        assert_write_lock_immediately_available(
            &mut probe,
            &format!("refused restore delete round {round}"),
        )
        .await;

        let mut ok_source = valid_rows.clone();
        let reports = target
            .db
            .restore_backup_rows(
                &snap,
                &snap,
                &mut ok_source,
                &RestoreContext::empty_database(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "delete round {round} valid restore failed right after refused restore: {error}"
                );
            });
        assert_eq!(reports.len(), 2);
        assert_eq!(count_rows(&target.db, "lock_early").await, 1);
        assert_eq!(count_rows(&target.db, "lock_items").await, 1);

        sqlx::query("DELETE FROM lock_items")
            .execute(target.db.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM lock_early")
            .execute(target.db.pool())
            .await
            .unwrap();
    }

    // 3. Burst of back-to-back refused restores directly followed by a valid restore (no probe
    //    between them) in WAL mode across a 4-connection pool.
    let wal_target = open_file_db("refused-then-valid-wal", 4, SqliteJournalMode::Wal).await;
    let mut wal_invalid = bulk_rows(200, 128);
    {
        let row = &mut wal_invalid.get_mut("lock_items").unwrap()[0];
        row.values.insert("label".into(), BackupValue::Integer(999));
        row.row_hash = canonical_row_hash(&row.table_name, &row.values);
    }
    for round in 0..15 {
        let mut refused_source = wal_invalid.clone();
        let err = wal_target
            .db
            .restore_backup_rows(
                &snap,
                &snap,
                &mut refused_source,
                &RestoreContext::empty_database(),
            )
            .await
            .unwrap_err();
        assert!(
            !is_sqlite_busy(&err),
            "wal burst {round} hit SQLITE_BUSY: {err}"
        );
    }
    let mut final_source = valid_rows;
    wal_target
        .db
        .restore_backup_rows(
            &snap,
            &snap,
            &mut final_source,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap();
    assert_eq!(count_rows(&wal_target.db, "lock_early").await, 1);
    assert_eq!(count_rows(&wal_target.db, "lock_items").await, 1);
}

/// When SQLite has already rolled back the transaction (e.g. a `RAISE(ROLLBACK, ...)` trigger),
/// the explicit rollback fails with "cannot rollback - no transaction is active". Restore and
/// import must still return the original database error and discard the stuck connection so the
/// pool remains usable.
#[tokio::test]
async fn restore_and_import_preserve_original_error_when_rollback_fails() {
    let target = open_file_db("rollback-failure", 1, SqliteJournalMode::Wal).await;
    let entities = entities();
    let snap = snapshot(&entities);
    let rows = sample_rows();

    sqlx::query(
        "CREATE TRIGGER force_rollback BEFORE INSERT ON lock_items \
         BEGIN SELECT RAISE(ROLLBACK, 'forced trigger rollback'); END",
    )
    .execute(target.db.pool())
    .await
    .unwrap();

    let mut source = rows.clone();
    let restore_err = target
        .db
        .restore_backup_rows(&snap, &snap, &mut source, &RestoreContext::empty_database())
        .await
        .unwrap_err();
    assert!(
        restore_err.to_string().contains("forced trigger rollback"),
        "expected original trigger error, got: {restore_err}"
    );
    assert!(
        !restore_err.to_string().contains("cannot rollback"),
        "rollback error masked original error: {restore_err}"
    );
    assert_eq!(count_rows(&target.db, "lock_early").await, 0);
    assert_eq!(count_rows(&target.db, "lock_items").await, 0);
    {
        let conn = target.db.pool().acquire().await.unwrap();
        assert!(
            !conn.is_in_transaction(),
            "connection must not return with stuck transaction depth after RAISE(ROLLBACK)"
        );
    }

    // Same for single-table import_table_rows (trigger on lock_early).
    sqlx::query(
        "CREATE TRIGGER force_early_rollback BEFORE INSERT ON lock_early \
         BEGIN SELECT RAISE(ROLLBACK, 'forced early trigger rollback'); END",
    )
    .execute(target.db.pool())
    .await
    .unwrap();
    let import_err = target
        .db
        .import_table_rows(
            &entities[0],
            &rows["lock_early"],
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap_err();
    assert!(
        import_err
            .to_string()
            .contains("forced early trigger rollback"),
        "expected original trigger error, got: {import_err}"
    );
    assert!(
        !import_err.to_string().contains("cannot rollback"),
        "rollback error masked original error: {import_err}"
    );

    sqlx::query("DROP TRIGGER force_rollback")
        .execute(target.db.pool())
        .await
        .unwrap();
    sqlx::query("DROP TRIGGER force_early_rollback")
        .execute(target.db.pool())
        .await
        .unwrap();
    let mut ok_source = rows;
    target
        .db
        .restore_backup_rows(
            &snap,
            &snap,
            &mut ok_source,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap();
    assert_eq!(count_rows(&target.db, "lock_early").await, 1);
    assert_eq!(count_rows(&target.db, "lock_items").await, 1);
}

/// When `BEGIN IMMEDIATE` fails immediately with `SQLITE_BUSY`, the pooled connection never
/// entered a transaction and must be returned open rather than closed (preserving connection
/// identity / session state on a single-connection pool).
#[tokio::test]
async fn busy_begin_immediate_keeps_pooled_connection_open() {
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-restore-busy-begin-{}.sqlite3",
        graphql_orm::uuid::Uuid::new_v4().simple()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let base_options = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.clone().busy_timeout(Duration::ZERO))
        .await
        .unwrap();
    let holder_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.busy_timeout(Duration::from_secs(5)))
        .await
        .unwrap();

    for ddl in [
        "CREATE TABLE lock_early (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE lock_items (id INTEGER PRIMARY KEY, early_id INTEGER NOT NULL REFERENCES lock_early(id), label TEXT NOT NULL)",
        "CREATE TABLE lock_scratch (id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    // TEMP tables are scoped to the specific SQLite connection; if the connection is closed
    // and replaced, `temp.busy_begin_marker` disappears.
    sqlx::query("CREATE TEMP TABLE busy_begin_marker (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO temp.busy_begin_marker (id) VALUES (1)")
        .execute(&pool)
        .await
        .unwrap();

    let db = Database::<SqliteBackend>::new(pool.clone());
    let entities = entities();
    let snap = snapshot(&entities);

    let mut holder = holder_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
        .execute(&mut *holder)
        .await
        .unwrap();

    let mut rows = sample_rows();
    let err = db
        .restore_backup_rows(&snap, &snap, &mut rows, &RestoreContext::empty_database())
        .await
        .expect_err("zero-timeout restore must fail with SQLITE_BUSY while writer holds lock");
    assert!(is_sqlite_busy(&err), "expected SQLITE_BUSY, got: {err}");

    holder.rollback().await.unwrap();

    let marker_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM temp.busy_begin_marker")
        .fetch_one(&pool)
        .await
        .unwrap_or_else(|error| {
            panic!("pooled connection was closed after SQLITE_BUSY on BEGIN IMMEDIATE: {error}");
        });
    assert_eq!(marker_rows, 1);

    let mut conn = pool.acquire().await.unwrap();
    assert!(!conn.is_in_transaction());
    let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
    tx.rollback().await.unwrap();
    drop(conn);

    holder_pool.close().await;
    pool.close().await;
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    let _ = std::fs::remove_file(format!("{}-journal", path.display()));
}

/// On both a caller-built raw single-connection `sqlite::memory:` pool (`Database::new(pool)`)
/// and a file-backed database, cancelling a restore after `BEGIN IMMEDIATE` or failing at
/// `COMMIT` (deferred foreign key violation) must roll back cleanly, release any write lock,
/// leave the connection usable, and keep the database and unrelated tables intact.
#[tokio::test]
async fn cancellation_and_failed_commit_preserve_raw_in_memory_and_file_databases() {
    struct PauseOnSecondTable {
        rows: BTreeMap<String, Vec<BackupRow>>,
        paused_tx: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl BackupTableRowSource for PauseOnSecondTable {
        fn table_names(&self) -> Vec<String> {
            self.rows.keys().cloned().collect()
        }

        async fn take_table_rows(
            &mut self,
            table_name: &str,
        ) -> graphql_orm::Result<Option<Vec<BackupRow>>> {
            if table_name == "lock_items" {
                if let Some(tx) = self.paused_tx.take() {
                    let _ = tx.send(());
                }
                std::future::pending::<()>().await;
            }
            Ok(self.rows.remove(table_name))
        }
    }

    async fn run_assertions(
        label: &str,
        db: &Database<SqliteBackend>,
        mut probe: Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>,
    ) {
        sqlx::query(
            "CREATE TABLE keep_outside_backup (id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO keep_outside_backup (id, note) VALUES (1, 'survives')")
            .execute(db.pool())
            .await
            .unwrap();

        let entities = entities();
        let snap = snapshot(&entities);
        let rows = sample_rows();

        // Case 1: cancel mid-restore after inserting lock_early (past BEGIN IMMEDIATE).
        let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
        let restore_db = db.clone();
        let restore_snap = snap.clone();
        let cancel_rows = rows.clone();
        let task = tokio::spawn(async move {
            let mut source = PauseOnSecondTable {
                rows: cancel_rows,
                paused_tx: Some(paused_tx),
            };
            let _ = restore_db
                .restore_backup_rows(
                    &restore_snap,
                    &restore_snap,
                    &mut source,
                    &RestoreContext::empty_database(),
                )
                .await;
        });
        paused_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let kept: String = sqlx::query_scalar("SELECT note FROM keep_outside_backup WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .unwrap_or_else(|error| {
                panic!("{label}: cancellation erased outside table: {error}");
            });
        assert_eq!(kept, "survives");
        assert_eq!(count_rows(db, "lock_early").await, 0);
        let mut conn = db.pool().acquire().await.unwrap();
        assert!(
            !conn.is_in_transaction(),
            "{label}: connection still in transaction after cancel"
        );
        let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
        tx.rollback().await.unwrap();
        drop(conn);

        // Case 2: COMMIT fails on a deferred foreign key violation in restore_backup_rows
        // (single-table snapshot of lock_items referencing missing lock_early.id = 999).
        let item_only_entities = vec![entities[1].clone()];
        let item_only_snap = snapshot(&item_only_entities);
        let orphan_values = BTreeMap::from([
            ("id".to_string(), BackupValue::Integer(42)),
            ("early_id".to_string(), BackupValue::Integer(999)),
            ("label".to_string(), BackupValue::String("orphan".into())),
        ]);
        let orphan_row = BackupRow {
            table_name: "lock_items".into(),
            primary_key: "42".into(),
            row_hash: canonical_row_hash("lock_items", &orphan_values),
            values: orphan_values,
        };
        let mut orphan_source =
            BTreeMap::from([("lock_items".to_string(), vec![orphan_row.clone()])]);
        let commit_err = db
            .restore_backup_rows(
                &item_only_snap,
                &item_only_snap,
                &mut orphan_source,
                &RestoreContext::empty_database(),
            )
            .await
            .unwrap_err();
        assert!(
            commit_err
                .as_database_error()
                .is_some_and(|e| e.is_foreign_key_violation()),
            "{label}: expected deferred FK commit failure, got: {commit_err}"
        );
        if let Some(probe) = probe.as_mut() {
            assert_write_lock_immediately_available(probe, "failed commit in restore_backup_rows")
                .await;
        }
        let kept: String = sqlx::query_scalar("SELECT note FROM keep_outside_backup WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .unwrap_or_else(|error| {
                panic!("{label}: failed commit erased outside table: {error}");
            });
        assert_eq!(kept, "survives");
        assert_eq!(count_rows(db, "lock_items").await, 0);

        // Same failed-commit check for import_table_rows.
        let import_commit_err = db
            .import_table_rows(
                &entities[1],
                &[orphan_row],
                &RestoreContext::empty_database(),
            )
            .await
            .unwrap_err();
        assert!(
            import_commit_err
                .as_database_error()
                .is_some_and(|e| e.is_foreign_key_violation()),
            "{label}: expected deferred FK commit failure on import, got: {import_commit_err}"
        );
        if let Some(probe) = probe.as_mut() {
            assert_write_lock_immediately_available(probe, "failed commit in import_table_rows")
                .await;
        }
        let kept: String = sqlx::query_scalar("SELECT note FROM keep_outside_backup WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(kept, "survives");

        // The pool's single connection is clean and a valid restore succeeds immediately.
        let mut ok_source = rows;
        db.restore_backup_rows(
            &snap,
            &snap,
            &mut ok_source,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap();
        assert_eq!(count_rows(db, "lock_early").await, 1);
        assert_eq!(count_rows(db, "lock_items").await, 1);
    }

    // 1. Caller-built raw single-connection `sqlite::memory:` pool (`Database::new(pool)`).
    let raw_opts = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(raw_opts)
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE lock_early (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE lock_items (id INTEGER PRIMARY KEY, early_id INTEGER NOT NULL REFERENCES lock_early(id) DEFERRABLE INITIALLY DEFERRED, label TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&raw_pool).await.unwrap();
    }
    let raw_db = Database::<SqliteBackend>::new(raw_pool);
    run_assertions("raw-in-memory", &raw_db, None).await;

    // 2. File-backed single-connection database (also checks immediate lock release on probe).
    let file = open_file_db_with_options(
        "cancel-and-failed-commit-file",
        1,
        SqliteJournalMode::Wal,
        None,
        true,
    )
    .await;
    let probe = open_warm_probe_connection(&file.zero_timeout_pool).await;
    run_assertions("file-db", &file.db, Some(probe)).await;
}

/// Drops restore and import futures at every poll point (`1, 2, 3, ...`) on a single-connection
/// pool—including the exact suspension window inside `BEGIN IMMEDIATE` before SQLx constructs its
/// `Transaction` guard—and verifies the pool's sole connection never comes back inside an open
/// transaction.
#[tokio::test]
async fn cancelled_restore_poll_sweep_leaves_single_connection_pool_clean() {
    let target =
        open_file_db_with_options("cancel-poll-sweep", 1, SqliteJournalMode::Wal, None, true).await;
    let entities = entities();
    let snap = snapshot(&entities);
    let valid_rows = sample_rows();

    let mut invalid_rows = valid_rows.clone();
    {
        let row = &mut invalid_rows.get_mut("lock_items").unwrap()[0];
        row.values.insert("label".into(), BackupValue::Integer(999));
        row.row_hash = canonical_row_hash(&row.table_name, &row.values);
    }

    let item_only_entities = vec![entities[1].clone()];
    let item_only_snap = snapshot(&item_only_entities);
    let orphan_values = BTreeMap::from([
        ("id".to_string(), BackupValue::Integer(42)),
        ("early_id".to_string(), BackupValue::Integer(999)),
        ("label".to_string(), BackupValue::String("orphan".into())),
    ]);
    let orphan_source = BTreeMap::from([(
        "lock_items".to_string(),
        vec![BackupRow {
            table_name: "lock_items".into(),
            primary_key: "42".into(),
            row_hash: canonical_row_hash("lock_items", &orphan_values),
            values: orphan_values,
        }],
    )]);

    // Sweep 1: valid restore_backup_rows, 2: refused restore_backup_rows, 3: failed-commit restore.
    for (case_name, case_snap, case_rows, expect_ok) in [
        ("valid-restore", &snap, &valid_rows, true),
        ("refused-restore", &snap, &invalid_rows, false),
        (
            "failed-commit-restore",
            &item_only_snap,
            &orphan_source,
            false,
        ),
    ] {
        let mut cancelled_points = 0usize;
        let mut finished = false;
        for polls in 1..200 {
            let db = target.db.clone();
            let s = case_snap.clone();
            let mut r = case_rows.clone();
            let outcome = CancelAfterPolls {
                future: Box::pin(async move {
                    db.restore_backup_rows(&s, &s, &mut r, &RestoreContext::empty_database())
                        .await
                }),
                remaining: polls,
            }
            .await;

            // Every cancelled poll point must leave the sole pooled connection out of a
            // transaction so `BEGIN IMMEDIATE` succeeds cleanly.
            let mut conn = target.db.pool().acquire().await.unwrap();
            assert!(
                !conn.is_in_transaction(),
                "{case_name} poll {polls}: connection returned inside a transaction"
            );
            let tx = conn
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "{case_name} poll {polls}: BEGIN IMMEDIATE failed after cancel: {error}"
                    );
                });
            tx.rollback().await.unwrap();
            drop(conn);

            match outcome {
                PollOutcome::Cancelled => {
                    cancelled_points += 1;
                    let early = count_rows(&target.db, "lock_early").await;
                    let items = count_rows(&target.db, "lock_items").await;
                    if expect_ok {
                        // Dropping the future after `COMMIT` was dispatched to the SQLite worker
                        // can observe either all tables rolled back (0, 0) or the whole atomic
                        // commit applied (1, 1), never a partial restore.
                        assert!(
                            (early, items) == (0, 0) || (early, items) == (1, 1),
                            "{case_name} poll {polls}: partial state ({early}, {items})"
                        );
                        if early != 0 || items != 0 {
                            sqlx::query("DELETE FROM lock_items")
                                .execute(target.db.pool())
                                .await
                                .unwrap();
                            sqlx::query("DELETE FROM lock_early")
                                .execute(target.db.pool())
                                .await
                                .unwrap();
                        }
                    } else {
                        assert_eq!(early, 0, "{case_name} poll {polls}");
                        assert_eq!(items, 0, "{case_name} poll {polls}");
                    }
                }
                PollOutcome::Finished(result) => {
                    assert_eq!(
                        result.is_ok(),
                        expect_ok,
                        "{case_name} unexpected final result: {result:?}"
                    );
                    sqlx::query("DELETE FROM lock_items")
                        .execute(target.db.pool())
                        .await
                        .unwrap();
                    sqlx::query("DELETE FROM lock_early")
                        .execute(target.db.pool())
                        .await
                        .unwrap();
                    finished = true;
                    break;
                }
            }
        }
        assert!(
            finished,
            "{case_name}: poll sweep did not reach completion within 200 polls"
        );
        assert!(
            cancelled_points >= 2,
            "{case_name}: sweep only observed {cancelled_points} cancellation points"
        );
    }

    // Sweep 4: single-table import_table_rows.
    let mut import_cancelled = 0usize;
    let mut import_finished = false;
    for polls in 1..200 {
        let db = target.db.clone();
        let entity = entities[0].clone();
        let rows = valid_rows["lock_early"].clone();
        let outcome = CancelAfterPolls {
            future: Box::pin(async move {
                db.import_table_rows(&entity, &rows, &RestoreContext::empty_database())
                    .await
            }),
            remaining: polls,
        }
        .await;

        let mut conn = target.db.pool().acquire().await.unwrap();
        assert!(
            !conn.is_in_transaction(),
            "import poll {polls}: connection returned inside a transaction"
        );
        let tx = conn
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap_or_else(|error| {
                panic!("import poll {polls}: BEGIN IMMEDIATE failed after cancel: {error}");
            });
        tx.rollback().await.unwrap();
        drop(conn);

        match outcome {
            PollOutcome::Cancelled => {
                import_cancelled += 1;
                let early = count_rows(&target.db, "lock_early").await;
                assert!(
                    early == 0 || early == 1,
                    "import poll {polls}: unexpected count {early}"
                );
                if early != 0 {
                    sqlx::query("DELETE FROM lock_early")
                        .execute(target.db.pool())
                        .await
                        .unwrap();
                }
            }
            PollOutcome::Finished(result) => {
                result.unwrap();
                sqlx::query("DELETE FROM lock_early")
                    .execute(target.db.pool())
                    .await
                    .unwrap();
                import_finished = true;
                break;
            }
        }
    }
    assert!(
        import_finished,
        "import poll sweep did not reach completion within 200 polls"
    );
    assert!(
        import_cancelled >= 2,
        "import sweep only observed {import_cancelled} cancellation points"
    );

    // Sweeps 5 & 6: `RAISE(ROLLBACK, ...)` trigger during restore_backup_rows and
    // import_table_rows in both WAL and DELETE journal modes. When SQLite ends the
    // transaction itself and the future is dropped at that point, the connection must
    // never return to the pool with SQLx transaction depth stuck at 1.
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let rb_target = open_file_db("cancel-raise-rollback", 1, mode).await;
        sqlx::query(
            "CREATE TRIGGER abort_early_with_rollback BEFORE INSERT ON lock_early \
             BEGIN SELECT RAISE(ROLLBACK, 'trigger rolled back transaction'); END",
        )
        .execute(rb_target.db.pool())
        .await
        .unwrap();

        let mut rb_restore_cancelled = 0usize;
        let mut rb_restore_finished = false;
        for polls in 1..200 {
            let db = rb_target.db.clone();
            let s = snap.clone();
            let mut r = valid_rows.clone();
            let outcome = CancelAfterPolls {
                future: Box::pin(async move {
                    db.restore_backup_rows(&s, &s, &mut r, &RestoreContext::empty_database())
                        .await
                }),
                remaining: polls,
            }
            .await;

            let mut conn = rb_target.db.pool().acquire().await.unwrap();
            assert!(
                !conn.is_in_transaction(),
                "raise-rollback restore ({mode:?}) poll {polls}: connection returned with stuck tx depth"
            );
            let tx = conn
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "raise-rollback restore ({mode:?}) poll {polls}: BEGIN IMMEDIATE failed: {error}"
                    );
                });
            tx.rollback().await.unwrap();
            drop(conn);

            match outcome {
                PollOutcome::Cancelled => {
                    rb_restore_cancelled += 1;
                    assert_eq!(count_rows(&rb_target.db, "lock_early").await, 0);
                }
                PollOutcome::Finished(result) => {
                    let error = result.expect_err("RAISE(ROLLBACK) trigger must fail restore");
                    assert!(
                        error
                            .to_string()
                            .contains("trigger rolled back transaction"),
                        "raise-rollback restore ({mode:?}): unexpected error {error}"
                    );
                    rb_restore_finished = true;
                    break;
                }
            }
        }
        assert!(
            rb_restore_finished,
            "raise-rollback restore ({mode:?}) sweep did not finish within 200 polls"
        );
        assert!(
            rb_restore_cancelled >= 2,
            "raise-rollback restore ({mode:?}) only observed {rb_restore_cancelled} cancels"
        );

        let mut rb_import_cancelled = 0usize;
        let mut rb_import_finished = false;
        for polls in 1..200 {
            let db = rb_target.db.clone();
            let entity = entities[0].clone();
            let rows = valid_rows["lock_early"].clone();
            let outcome = CancelAfterPolls {
                future: Box::pin(async move {
                    db.import_table_rows(&entity, &rows, &RestoreContext::empty_database())
                        .await
                }),
                remaining: polls,
            }
            .await;

            let mut conn = rb_target.db.pool().acquire().await.unwrap();
            assert!(
                !conn.is_in_transaction(),
                "raise-rollback import ({mode:?}) poll {polls}: connection returned with stuck tx depth"
            );
            let tx = conn
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "raise-rollback import ({mode:?}) poll {polls}: BEGIN IMMEDIATE failed: {error}"
                    );
                });
            tx.rollback().await.unwrap();
            drop(conn);

            match outcome {
                PollOutcome::Cancelled => {
                    rb_import_cancelled += 1;
                    assert_eq!(count_rows(&rb_target.db, "lock_early").await, 0);
                }
                PollOutcome::Finished(result) => {
                    let error = result.expect_err("RAISE(ROLLBACK) trigger must fail import");
                    assert!(
                        error
                            .to_string()
                            .contains("trigger rolled back transaction"),
                        "raise-rollback import ({mode:?}): unexpected error {error}"
                    );
                    rb_import_finished = true;
                    break;
                }
            }
        }
        assert!(
            rb_import_finished,
            "raise-rollback import ({mode:?}) sweep did not finish within 200 polls"
        );
        assert!(
            rb_import_cancelled >= 2,
            "raise-rollback import ({mode:?}) only observed {rb_import_cancelled} cancels"
        );
    }

    // Also verify cancelling while waiting inside BEGIN IMMEDIATE on another connection's lock.
    let target_b = open_file_db("cancel-during-begin", 1, SqliteJournalMode::Wal).await;
    let mut holder = target_b
        .holder_pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
        .execute(&mut *holder)
        .await
        .unwrap();

    let restore_db_b = target_b.db.clone();
    let restore_snap_b = snap.clone();
    let cancel_rows_b = valid_rows.clone();
    let entered_source = Arc::new(AtomicBool::new(false));
    let entered_flag = Arc::clone(&entered_source);
    struct FlagSource {
        rows: BTreeMap<String, Vec<BackupRow>>,
        entered: Arc<AtomicBool>,
    }
    impl BackupTableRowSource for FlagSource {
        fn table_names(&self) -> Vec<String> {
            self.rows.keys().cloned().collect()
        }
        async fn take_table_rows(
            &mut self,
            table_name: &str,
        ) -> graphql_orm::Result<Option<Vec<BackupRow>>> {
            self.entered.store(true, Ordering::SeqCst);
            Ok(self.rows.remove(table_name))
        }
    }
    let task_b = tokio::spawn(async move {
        let mut source = FlagSource {
            rows: cancel_rows_b,
            entered: entered_flag,
        };
        let _ = restore_db_b
            .restore_backup_rows(
                &restore_snap_b,
                &restore_snap_b,
                &mut source,
                &RestoreContext::empty_database(),
            )
            .await;
    });
    wait_for_pool_busy(target_b.db.pool()).await;
    task_b.abort();
    assert!(task_b.await.unwrap_err().is_cancelled());
    holder.commit().await.unwrap();

    assert!(!entered_source.load(Ordering::SeqCst));
    let mut ok_source_b = valid_rows;
    target_b
        .db
        .restore_backup_rows(
            &snap,
            &snap,
            &mut ok_source_b,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap();
    assert_eq!(count_rows(&target_b.db, "lock_early").await, 1);
    assert_eq!(count_rows(&target_b.db, "lock_items").await, 1);
}

/// Dry-run validation performs no writes and never blocks on an active SQLite write lock.
#[tokio::test]
async fn dry_run_writes_nothing_and_does_not_take_write_lock() {
    let target = open_file_db("dry-run-no-lock", 1, SqliteJournalMode::Wal).await;
    let entities = entities();
    let snap = snapshot(&entities);
    let rows = sample_rows();

    let mut holder = target
        .holder_pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
        .execute(&mut *holder)
        .await
        .unwrap();

    let mut source = rows.clone();
    let reports = target
        .db
        .restore_backup_rows(&snap, &snap, &mut source, &RestoreContext::dry_run())
        .await
        .unwrap();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|report| report.rows_imported == 0));
    assert!(reports.iter().all(|report| report.rows_validated == 1));

    let single_report = target
        .db
        .import_table_rows(
            &entities[0],
            &rows["lock_early"],
            &RestoreContext::dry_run(),
        )
        .await
        .unwrap();
    assert_eq!(single_report.rows_imported, 0);
    assert_eq!(single_report.rows_validated, 1);

    holder.rollback().await.unwrap();
    assert_eq!(count_rows(&target.db, "lock_early").await, 0);
    assert_eq!(count_rows(&target.db, "lock_items").await, 0);
}
