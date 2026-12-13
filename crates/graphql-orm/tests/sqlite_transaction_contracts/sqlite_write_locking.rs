//! SQLite write-lock acquisition, rollback-before-return, cancellation, and deferred-default
//! contracts for audited ORM transactions (#1554).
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
use std::any::Any;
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

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "lock_cas_items",
    plural = "LockCasItems",
    default_sort = "id ASC"
)]
struct LockCasItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(version, default = "0")]
    version: i64,
    #[filterable(type = "string")]
    #[sortable]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "lock_composite_grants",
    plural = "LockCompositeGrants",
    repository_mutations = true,
    unique_composite = "tenant_id,grant_key",
    default_sort = "tenant_id ASC, grant_key ASC"
)]
struct LockCompositeGrant {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    grant_key: String,
    #[filterable(type = "string")]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "lock_search_docs",
    plural = "LockSearchDocs",
    backend = "sqlite"
)]
#[graphql_orm(search(index = true, tokenizer = "unicode61", min_token_len = 2))]
struct LockSearchDoc {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    #[filterable(type = "string")]
    title: String,
}

#[derive(Clone)]
struct AllowAllEntityPolicy;

impl EntityPolicy for AllowAllEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Clone)]
struct AllowAllRowPolicy;

impl RowPolicy for AllowAllRowPolicy {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

struct LockFileDb {
    path: PathBuf,
    db: Database<SqliteBackend>,
    holder_pool: sqlx::SqlitePool,
    short_busy_pool: sqlx::SqlitePool,
    zero_timeout_pool: sqlx::SqlitePool,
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
            .connect_with(base_options.clone())
            .await
            .unwrap();
        let short_busy_pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .connect_with(
                base_options
                    .clone()
                    .busy_timeout(Duration::from_millis(100)),
            )
            .await
            .unwrap();
        let zero_timeout_pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .connect_with(base_options.busy_timeout(Duration::ZERO))
            .await
            .unwrap();
        sqlx::query("CREATE TABLE lock_scratch (id INTEGER PRIMARY KEY, note TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let mut db = Database::<SqliteBackend>::with_entity_policy(pool, AllowAllEntityPolicy);
        db.set_row_policy(AllowAllRowPolicy);
        Self {
            path,
            db,
            holder_pool,
            short_busy_pool,
            zero_timeout_pool,
        }
    }

    async fn apply_entities(&self) {
        let plan = self
            .db
            .schema()
            .plan_migration_to_entities(
                "write-lock-init",
                "write lock test schema",
                &[
                    LockCasItem::metadata(),
                    LockCompositeGrant::metadata(),
                    LockSearchDoc::metadata(),
                ],
            )
            .await
            .unwrap();
        self.db
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .unwrap();
    }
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
            "timed out waiting for task to acquire its pool connection"
        );
        tokio::task::yield_now().await;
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

/// `prepare_migration_runtime` (`ensure_sqlite_migration_history_table`) reads `sqlite_master` /
/// `PRAGMA table_info` before creating or upgrading the history table; it must take
/// `BEGIN IMMEDIATE` on SQLite.
#[tokio::test]
async fn sqlite_ensure_migration_history_table_waits_for_concurrent_writer_lock() {
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = LockFileDb::open("history-table", 1, mode).await;
        let mut holder = target
            .holder_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
            .execute(&mut *holder)
            .await
            .unwrap();

        let pool = target.db.pool().clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut task = tokio::spawn(async move {
            let _ = started_tx.send(());
            <SqliteBackend as MigrationBackend>::prepare_migration_runtime(&pool).await
        });

        started_rx.await.unwrap();
        wait_for_pool_busy(target.db.pool()).await;

        let finished_early = tokio::select! {
            result = &mut task => Some(result.unwrap()),
            busy = target.short_busy_pool.begin_with("BEGIN IMMEDIATE") => {
                let err = busy.expect_err("holder must still own the SQLite write lock");
                assert!(is_sqlite_busy(&err), "expected SQLITE_BUSY from probe, got {err}");
                None
            }
        };
        if let Some(result) = finished_early {
            let _ = holder.rollback().await;
            panic!(
                "prepare_migration_runtime completed while write lock was held ({mode:?}): {result:?}"
            );
        }

        holder.commit().await.unwrap();
        task.await.unwrap().unwrap_or_else(|error| {
            panic!("prepare_migration_runtime failed after writer committed ({mode:?}): {error}");
        });
    }
}

/// Legacy (non-owned) `apply_migration_statements_transactionally` reads catalog / FK scope
/// before executing DDL writes; it must also start with `BEGIN IMMEDIATE` on SQLite.
#[tokio::test]
async fn sqlite_legacy_migration_apply_waits_for_concurrent_writer_lock() {
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = LockFileDb::open("legacy-migrate", 1, mode).await;
        <SqliteBackend as MigrationBackend>::prepare_migration_runtime(target.db.pool())
            .await
            .unwrap();

        // Include `PRAGMA foreign_keys = OFF` so the legacy path reads `sqlite_master`
        // (triggers / FK scope) inside the transaction before executing the CREATE TABLE write.
        let statements = vec![
            "PRAGMA foreign_keys = OFF".to_string(),
            "CREATE TABLE legacy_lock_target (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"
                .to_string(),
            "PRAGMA foreign_keys = ON".to_string(),
        ];

        let mut holder = target
            .holder_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
            .execute(&mut *holder)
            .await
            .unwrap();

        let pool = target.db.pool().clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut task = tokio::spawn(async move {
            let _ = started_tx.send(());
            <SqliteBackend as MigrationBackend>::apply_migration_statements_transactionally(
                &pool,
                "20261213_legacy_lock_test",
                "legacy sqlite lock test",
                &statements,
                None,
                true,
            )
            .await
        });

        started_rx.await.unwrap();
        wait_for_pool_busy(target.db.pool()).await;

        let finished_early = tokio::select! {
            result = &mut task => Some(result.unwrap()),
            busy = target.short_busy_pool.begin_with("BEGIN IMMEDIATE") => {
                let err = busy.expect_err("holder must still own the SQLite write lock");
                assert!(is_sqlite_busy(&err), "expected SQLITE_BUSY from probe, got {err}");
                None
            }
        };
        if let Some(result) = finished_early {
            let _ = holder.rollback().await;
            panic!(
                "legacy apply_migration completed while write lock was held ({mode:?}): {result:?}"
            );
        }

        holder.commit().await.unwrap();
        task.await.unwrap().unwrap_or_else(|error| {
            panic!("legacy apply_migration failed after writer committed ({mode:?}): {error}");
        });
    }
}

/// `__compare_and_swap` reads the current row before `UPDATE ... RETURNING`; it must take
/// `BEGIN IMMEDIATE` on SQLite so a concurrent writer causes a busy-timeout wait instead of
/// an immediate `SQLITE_BUSY`.
#[tokio::test]
async fn sqlite_compare_and_swap_waits_for_concurrent_writer_lock() {
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = LockFileDb::open("cas-lock", 1, mode).await;
        target.apply_entities().await;
        let created = LockCasItem::insert(
            &target.db,
            CreateLockCasItemInput {
                id: "cas-1".into(),
                label: "initial".into(),
            },
        )
        .await
        .unwrap();

        let mut holder = target
            .holder_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
            .execute(&mut *holder)
            .await
            .unwrap();

        let db = target.db.clone();
        let id = created.id.clone();
        let version = created.version;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut task = tokio::spawn(async move {
            let _ = started_tx.send(());
            LockCasItem::compare_and_swap(
                &db,
                &id,
                version,
                LockCasItemWhereInput::default(),
                UpdateLockCasItemInput {
                    label: Some("updated".into()),
                },
            )
            .await
        });

        started_rx.await.unwrap();
        wait_for_pool_busy(target.db.pool()).await;

        let finished_early = tokio::select! {
            result = &mut task => Some(result.unwrap()),
            busy = target.short_busy_pool.begin_with("BEGIN IMMEDIATE") => {
                let err = busy.expect_err("holder must still own the SQLite write lock");
                assert!(is_sqlite_busy(&err), "expected SQLITE_BUSY from probe, got {err}");
                None
            }
        };
        if let Some(result) = finished_early {
            let _ = holder.rollback().await;
            panic!("compare_and_swap completed while write lock was held ({mode:?}): {result:?}");
        }

        holder.commit().await.unwrap();
        let outcome = task.await.unwrap().unwrap_or_else(|error| {
            panic!("compare_and_swap failed after writer committed ({mode:?}): {error}");
        });
        assert!(matches!(outcome, ConditionalUpdateOutcome::Updated(_)));
    }
}

/// Composite-key standalone runners (`update_by_key`, `update_if`, `delete_by_key`) read the
/// row before updating/deleting; they must take `BEGIN IMMEDIATE` on SQLite.
#[tokio::test]
async fn sqlite_composite_key_mutations_wait_for_concurrent_writer_lock() {
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = LockFileDb::open("composite-lock", 1, mode).await;
        target.apply_entities().await;
        let key = LockCompositeGrantKey {
            tenant_id: "t1".into(),
            grant_key: "g1".into(),
        };
        LockCompositeGrant::insert(
            &target.db,
            CreateLockCompositeGrantInput {
                tenant_id: "t1".into(),
                grant_key: "g1".into(),
                label: "v1".into(),
            },
        )
        .await
        .unwrap();

        for (step_name, op) in ["update_by_key", "update_if", "delete_by_key"]
            .into_iter()
            .enumerate()
        {
            let mut holder = target
                .holder_pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap();
            sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (?1, ?2)")
                .bind(step_name as i64 + 1)
                .bind(op)
                .execute(&mut *holder)
                .await
                .unwrap();

            let db = target.db.clone();
            let key = key.clone();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let mut task = tokio::spawn(async move {
                let _ = started_tx.send(());
                match op {
                    "update_by_key" => LockCompositeGrant::update_by_key(
                        &db,
                        &key,
                        UpdateLockCompositeGrantInput {
                            label: Some("v2".into()),
                        },
                    )
                    .await
                    .map(|updated| assert!(updated.is_some())),
                    "update_if" => LockCompositeGrant::update_if(
                        &db,
                        &key,
                        LockCompositeGrantWhereInput {
                            label: Some(StringFilter {
                                eq: Some("v2".into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        UpdateLockCompositeGrantInput {
                            label: Some("v3".into()),
                        },
                    )
                    .await
                    .map(|outcome| assert!(matches!(outcome, PredicateUpdateOutcome::Updated(_)))),
                    "delete_by_key" => LockCompositeGrant::delete_by_key(&db, &key)
                        .await
                        .map(|deleted| assert!(deleted)),
                    _ => unreachable!(),
                }
            });

            started_rx.await.unwrap();
            wait_for_pool_busy(target.db.pool()).await;

            let finished_early = tokio::select! {
                result = &mut task => Some(result.unwrap()),
                busy = target.short_busy_pool.begin_with("BEGIN IMMEDIATE") => {
                    let err = busy.expect_err("holder must still own the SQLite write lock");
                    assert!(is_sqlite_busy(&err), "expected SQLITE_BUSY from probe, got {err}");
                    None
                }
            };
            if let Some(result) = finished_early {
                let _ = holder.rollback().await;
                panic!("composite {op} completed while write lock was held ({mode:?}): {result:?}");
            }

            holder.commit().await.unwrap();
            task.await.unwrap().unwrap_or_else(|error| {
                panic!("composite {op} failed after writer committed ({mode:?}): {error}");
            });
        }
    }
}

/// `__rebuild_search_index` reads all entity rows before writing FTS documents; it must take
/// `BEGIN IMMEDIATE` on SQLite.
#[tokio::test]
async fn sqlite_rebuild_search_index_waits_for_concurrent_writer_lock() {
    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = LockFileDb::open("rebuild-search", 1, mode).await;
        target.apply_entities().await;
        LockSearchDoc::insert(
            &target.db,
            CreateLockSearchDocInput {
                title: "searchable title".into(),
            },
        )
        .await
        .unwrap();

        let mut holder = target
            .holder_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        sqlx::query("INSERT INTO lock_scratch (id, note) VALUES (1, 'holding')")
            .execute(&mut *holder)
            .await
            .unwrap();

        let db = target.db.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut task = tokio::spawn(async move {
            let _ = started_tx.send(());
            LockSearchDoc::rebuild_search_index(&db).await
        });

        started_rx.await.unwrap();
        wait_for_pool_busy(target.db.pool()).await;

        let finished_early = tokio::select! {
            result = &mut task => Some(result.unwrap()),
            busy = target.short_busy_pool.begin_with("BEGIN IMMEDIATE") => {
                let err = busy.expect_err("holder must still own the SQLite write lock");
                assert!(is_sqlite_busy(&err), "expected SQLITE_BUSY from probe, got {err}");
                None
            }
        };
        if let Some(result) = finished_early {
            let _ = holder.rollback().await;
            panic!(
                "rebuild_search_index completed while write lock was held ({mode:?}): {result:?}"
            );
        }

        holder.commit().await.unwrap();
        task.await.unwrap().unwrap_or_else(|error| {
            panic!("rebuild_search_index failed after writer committed ({mode:?}): {error}");
        });
    }
}

/// Zero-sleep deterministic check: when a `MutationPhase::Before` hook reads on the transaction
/// during `insert` / `insert_many`, a zero-timeout probe must observe `SQLITE_BUSY` because the
/// write lock was already acquired at transaction start.
#[tokio::test]
async fn sqlite_insert_with_reading_before_hook_holds_write_lock_from_start() {
    struct ReadingBeforeHook {
        probe_pool: sqlx::SqlitePool,
        probe_saw_busy: Arc<AtomicBool>,
    }

    impl MutationHook for ReadingBeforeHook {
        fn on_mutation<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            hook_ctx: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if event.phase == MutationPhase::Before && event.action == ChangeAction::Created {
                    // Read inside the transaction before the INSERT runs.
                    let _ = hook_ctx
                        .fetch_rows("SELECT COUNT(*) FROM lock_cas_items", &[])
                        .await
                        .map_err(|e| async_graphql::Error::new(e.to_string()))?;
                    match self.probe_pool.begin_with("BEGIN IMMEDIATE").await {
                        Err(error) if is_sqlite_busy(&error) => {
                            self.probe_saw_busy.store(true, Ordering::SeqCst);
                        }
                        Ok(tx) => {
                            let _ = tx.rollback().await;
                        }
                        Err(other) => return Err(async_graphql::Error::new(other.to_string())),
                    }
                }
                Ok(())
            })
        }
    }

    for mode in [SqliteJournalMode::Wal, SqliteJournalMode::Delete] {
        let target = LockFileDb::open("insert-hook-lock", 2, mode).await;
        target.apply_entities().await;
        let saw_busy = Arc::new(AtomicBool::new(false));
        let db = Database::<SqliteBackend>::with_mutation_hook(
            target.db.pool().clone(),
            ReadingBeforeHook {
                probe_pool: target.zero_timeout_pool.clone(),
                probe_saw_busy: saw_busy.clone(),
            },
        );

        LockCasItem::insert(
            &db,
            CreateLockCasItemInput {
                id: "ins-1".into(),
                label: "one".into(),
            },
        )
        .await
        .unwrap();
        assert!(
            saw_busy.swap(false, Ordering::SeqCst),
            "insert did not hold SQLite write lock before MutationPhase::Before hook ({mode:?})"
        );

        LockCasItem::insert_many(
            &db,
            vec![CreateLockCasItemInput {
                id: "ins-2".into(),
                label: "many-1".into(),
            }],
        )
        .await
        .unwrap();
        assert!(
            saw_busy.swap(false, Ordering::SeqCst),
            "insert_many did not hold SQLite write lock before MutationPhase::Before hook ({mode:?})"
        );
    }
}

/// `Database::transaction(TransactionMode::StateMachine, ...)` on SQLite must:
/// 1. Never return a connection with an open transaction when cancelled during `BEGIN IMMEDIATE`.
/// 2. Preserve caller-built single-connection `sqlite::memory:` pools on post-`BEGIN` cancellation
///    and on clean failed commits (deferred foreign key violation).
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
    assert!(finished && cancelled >= 2);

    // 2. Caller-built single-connection `sqlite::memory:` pool (`Database::new(pool)`):
    // post-`BEGIN IMMEDIATE` cancellation and failed deferred-FK commit keep the database intact.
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

    // 2b. Failed commit (deferred FK violation at COMMIT time) preserves raw in-memory DB.
    let commit_err = mem_db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.execute(
                    "INSERT INTO deferred_child (id, parent_id) VALUES (1, 999)",
                    &[],
                )
                .await
                .unwrap();
                Ok(())
            })
        })
        .await
        .expect_err("deferred FK violation must fail at commit");
    let _ = commit_err;

    let count_after_commit_err: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM keep_parent")
        .fetch_one(mem_db.pool())
        .await
        .unwrap_or_else(|error| {
            panic!("caller-built sqlite::memory: lost data on failed commit: {error}")
        });
    assert_eq!(count_after_commit_err, 1);
    let mut conn = mem_db.pool().acquire().await.unwrap();
    assert!(!conn.is_in_transaction());
    let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
    tx.rollback().await.unwrap();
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
