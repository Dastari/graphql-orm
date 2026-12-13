//! SQLite restore and import locking, rollback-before-return, cancellation, and dry-run contracts.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::{graphql::orm::*, prelude::*};
use sqlx::{
    Connection as _, Row,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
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
    }
}

async fn open_file_db(
    label: &str,
    max_connections: u32,
    journal_mode: SqliteJournalMode,
) -> FileDb {
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-restore-lock-{label}-{}.sqlite3",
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
        .connect_with(base_options.clone())
        .await
        .unwrap();
    let zero_timeout_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(base_options.busy_timeout(Duration::ZERO))
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE lock_early (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE lock_items (id INTEGER PRIMARY KEY, early_id INTEGER NOT NULL REFERENCES lock_early(id), label TEXT NOT NULL)",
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

async fn assert_write_lock_immediately_available(
    zero_timeout_pool: &sqlx::SqlitePool,
    context: &str,
) {
    let mut conn = zero_timeout_pool.acquire().await.unwrap();
    let tx = conn
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap_or_else(|error| {
            panic!("write lock was still held after {context}: {error}");
        });
    tx.rollback().await.unwrap();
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

fn bulk_rows(early_count: i64) -> BTreeMap<String, Vec<BackupRow>> {
    let early_rows = (1..=early_count)
        .map(|id| {
            let values = BTreeMap::from([
                ("id".to_string(), BackupValue::Integer(id)),
                (
                    "label".to_string(),
                    BackupValue::String(format!("row-{id:06}-{}", "x".repeat(128))),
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

/// A refused restore or import finishes its rollback before returning the error, and a valid
/// restore directly after a refused one succeeds reliably across many iterations.
#[tokio::test]
async fn valid_restore_directly_after_refused_restores_releases_lock_before_return() {
    let target = open_file_db("refused-then-valid", 4, SqliteJournalMode::Wal).await;
    let entities = entities();
    let snap = snapshot(&entities);
    let valid_rows = sample_rows();

    // Insert enough rows in the first table before the second table is refused that an
    // asynchronous rollback on drop would still be holding the SQLite write lock when
    // `restore_backup_rows` returns.
    let mut invalid_second_table = bulk_rows(1_500);
    {
        let row = &mut invalid_second_table.get_mut("lock_items").unwrap()[0];
        row.values.insert("label".into(), BackupValue::Integer(999));
        row.row_hash = canonical_row_hash(&row.table_name, &row.values);
    }

    // 1. Single-table import refused after inserting rows (bad row hash) must finish rollback
    //    before returning the error.
    let mut bad_hash_rows = bulk_rows(1_500).remove("lock_early").unwrap();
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
    assert_write_lock_immediately_available(&target.zero_timeout_pool, "refused import_table_rows")
        .await;
    assert_eq!(count_rows(&target.db, "lock_early").await, 0);

    // 2. Repeated refused-then-valid full restores across a multi-connection pool.
    for round in 0..20 {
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
            "round {round} refused restore hit SQLITE_BUSY: {err}"
        );
        assert_write_lock_immediately_available(
            &target.zero_timeout_pool,
            &format!("refused restore round {round}"),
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
                panic!("round {round} valid restore failed right after refused restore: {error}");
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

    // 3. Burst of back-to-back refused restores directly followed by a valid restore.
    for round in 0..10 {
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
            "burst {round} hit SQLITE_BUSY: {err}"
        );
    }
    let mut final_source = valid_rows.clone();
    target
        .db
        .restore_backup_rows(
            &snap,
            &snap,
            &mut final_source,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap();
    assert_eq!(count_rows(&target.db, "lock_early").await, 1);
    assert_eq!(count_rows(&target.db, "lock_items").await, 1);
}

/// When SQLite has already rolled back the transaction (e.g. a `RAISE(ROLLBACK, ...)` trigger),
/// the explicit rollback fails with "cannot rollback - no transaction is active". Restore and
/// import must still return the original database error and leave the pool usable.
#[tokio::test]
async fn restore_and_import_preserve_original_error_when_rollback_fails() {
    let target = open_file_db("rollback-failure", 2, SqliteJournalMode::Wal).await;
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
    let mut ok_source = rows.clone();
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

/// Dropping/cancelling a restore future mid-transaction (after importing the first table) or while
/// waiting on `BEGIN IMMEDIATE` rolls back all partial work and never returns a dirty connection
/// to the pool.
#[tokio::test]
async fn cancelled_restore_rolls_back_and_leaves_pool_clean() {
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

    // Part A: cancel after lock_early has already been inserted inside the restore transaction.
    let target = open_file_db("cancel-mid-restore", 1, SqliteJournalMode::Wal).await;
    let entities = entities();
    let snap = snapshot(&entities);
    let rows = sample_rows();

    let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
    let restore_db = target.db.clone();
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

    assert_eq!(count_rows(&target.db, "lock_early").await, 0);
    assert_eq!(count_rows(&target.db, "lock_items").await, 0);

    // A subsequent valid restore on the same 1-connection pool must succeed cleanly.
    let mut ok_source = rows.clone();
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

    // Part B: cancel while waiting inside BEGIN IMMEDIATE on another connection's write lock.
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
    let cancel_rows_b = rows.clone();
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
    let mut ok_source_b = rows;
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
