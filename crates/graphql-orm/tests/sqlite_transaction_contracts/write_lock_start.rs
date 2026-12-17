//! On SQLite every ORM write runs under the write lock from its first statement (#1564): it
//! waits for `busy_timeout` behind another writer, and however it ends, its connection returns to
//! the pool without an open transaction, a held lock, or suspended foreign keys.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{
    IpAddrSortNormalizer, ManagedTableSet, MigrationStep, MutationHook, MutationPhase,
    OwnedPlannedMigration, PlanOptions, RuntimeMigrationLimits, RuntimeSchema,
    SortKeyRebuildOptions, render_migration_step,
};
use graphql_orm::prelude::*;
use serde::{Deserialize, Serialize};
use sqlx::{
    Connection as _,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions},
};
use std::future::Future;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);
const JOURNALS: [SqliteJournalMode; 2] = [SqliteJournalMode::Wal, SqliteJournalMode::Delete];

#[derive(
    SimpleObject,
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    Clone,
    Debug,
    Serialize,
    Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    table = "start_orders",
    plural = "StartOrders",
    backend = "sqlite",
    policy = "open"
)]
struct StartOrder {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(version, default = "0")]
    version: i64,
    #[filterable(type = "string")]
    label: String,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "StartLine",
        from = "id",
        to = "order_id",
        multiple,
        nested_create
    )]
    lines: Vec<StartLine>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    table = "start_lines",
    plural = "StartLines",
    backend = "sqlite",
    nested_create_keys = ["order_id"],
    policy = "open"
)]
struct StartLine {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    order_id: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    table = "start_grants",
    plural = "StartGrants",
    backend = "sqlite",
    repository_mutations = true,
    unique_composite = "tenant_id,grant_key",
    upsert = "tenant_id,grant_key",
    default_sort = "tenant_id ASC, grant_key ASC",
    policy = "open"
)]
struct StartGrant {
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

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    table = "start_docs",
    plural = "StartDocs",
    backend = "sqlite",
    policy = "open"
)]
#[graphql_orm(search(index = true, tokenizer = "unicode61", min_token_len = 2))]
struct StartDoc {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    #[filterable(type = "string")]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    table = "start_addresses",
    plural = "StartAddresses",
    backend = "sqlite",
    policy = "open"
)]
struct StartAddress {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    address: Option<String>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    dependent_deletes,
    table = "start_parents",
    plural = "StartParents",
    backend = "sqlite",
    default_sort = "id ASC",
    policy = "open"
)]
struct StartParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    dependent_deletes,
    table = "start_children",
    plural = "StartChildren",
    backend = "sqlite",
    default_sort = "id ASC",
    policy = "open"
)]
struct StartChild {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    parent_id: String,
    label: String,
    #[relation(
        target = "StartParent",
        from = "parent_id",
        to = "id",
        on_delete = "cascade"
    )]
    parent: Option<StartParent>,
}

/// The target of an owned migration.
#[derive(GraphQLSchemaEntity, Clone, Debug, Serialize, Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "start_notes",
    plural = "StartNotes",
    default_sort = "id ASC"
)]
struct StartNote {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    label: String,
}

/// Composite repository writes need explicit policy providers.
struct AllowAll;

impl EntityPolicy for AllowAll {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

impl RowPolicy for AllowAll {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

schema_roots! {
    auth: "none",
    entities: [StartOrder, StartLine, StartGrant, StartDoc, StartAddress, StartParent, StartChild],
}

/// Generated and repository writes. Those in [`FIRST_STATEMENT`] take the lock with their first
/// statement, the rest when they begin.
const WRITES: [&str; 19] = [
    "insert",
    "insert_many",
    "graphql_create",
    "graphql_nested_create",
    "insert_if_absent",
    "composite_insert",
    "compare_and_swap",
    "update_by_key",
    "update_if",
    "delete_by_key",
    "rebuild_search_index",
    "rebuild_search_document",
    "rebuild_sort_keys",
    "repository_update",
    "repository_delete",
    "graphql_update",
    "graphql_delete",
    "graphql_dependent_delete",
    "state_machine",
];

/// Writes whose `Before` hook runs ahead of their first statement.
const CREATES: [&str; 6] = [
    "insert",
    "insert_many",
    "graphql_create",
    "graphql_nested_create",
    "insert_if_absent",
    "composite_insert",
];

fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

async fn graphql(db: &Database<SqliteBackend>, mutation: String) -> Result<(), String> {
    let dependents =
        StaticDependentDeletes::<SqliteBackend>::new(RuntimeDependentLimits::new(10, 4).unwrap())
            .register::<StartParent>()
            .unwrap()
            .register::<StartChild>()
            .unwrap();
    let schema = schema_builder(db.clone()).data(dependents).finish();
    let response = schema.execute(mutation).await;
    if !response.errors.is_empty() || response.data.to_string().contains("success: false") {
        return Err(format!("{:?} {}", response.errors, response.data));
    }
    Ok(())
}

/// Run `write` against the rows of [`Rig::seed`], writing `label`.
fn run<'a>(
    db: &'a Database<SqliteBackend>,
    write: &'a str,
    label: &'a str,
) -> BoxFuture<'a, Result<(), String>> {
    let order = |id: &str| CreateStartOrderInput {
        id: id.into(),
        label: label.into(),
    };
    let grant = |key: &str| CreateStartGrantInput {
        tenant_id: "t".into(),
        grant_key: key.into(),
        label: label.into(),
    };
    let key = StartGrantKey {
        tenant_id: "t".into(),
        grant_key: "seed".into(),
    };
    let seed = "seed".to_string();
    match write {
        "insert" => {
            let input = order("new");
            Box::pin(async move {
                StartOrder::insert(db, input)
                    .await
                    .map(drop)
                    .map_err(error_text)
            })
        }
        "insert_many" => {
            let input = vec![order("new"), order("new-2")];
            Box::pin(async move {
                StartOrder::insert_many(db, input)
                    .await
                    .map(drop)
                    .map_err(error_text)
            })
        }
        "graphql_create" => Box::pin(graphql(
            db,
            format!(
                r#"mutation {{ createStartOrder(input: {{ id: "new", label: "{label}" }}) {{ success error }} }}"#
            ),
        )),
        "graphql_nested_create" => Box::pin(graphql(
            db,
            format!(
                r#"mutation {{ createStartOrder(input: {{ id: "new", label: "ok", lines: [{{ id: "line", label: "{label}" }}] }}) {{ success error }} }}"#
            ),
        )),
        "insert_if_absent" => {
            let input = grant("new");
            Box::pin(async move {
                match StartGrant::insert_if_absent(db, input).await {
                    Ok(InsertIfAbsentOutcome::Inserted(_)) => Ok(()),
                    other => Err(format!("{other:?}")),
                }
            })
        }
        "composite_insert" => {
            let input = grant("new");
            Box::pin(async move {
                StartGrant::insert(db, input)
                    .await
                    .map(drop)
                    .map_err(error_text)
            })
        }
        "compare_and_swap" => Box::pin(async move {
            match StartOrder::compare_and_swap(
                db,
                &seed,
                0,
                StartOrderWhereInput::default(),
                UpdateStartOrderInput {
                    label: Some(label.into()),
                },
            )
            .await
            {
                Ok(ConditionalUpdateOutcome::Updated(_)) => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }),
        "update_by_key" => Box::pin(async move {
            match StartGrant::update_by_key(
                db,
                &key,
                UpdateStartGrantInput {
                    label: Some(label.into()),
                },
            )
            .await
            {
                Ok(Some(_)) => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }),
        "update_if" => Box::pin(async move {
            match StartGrant::update_if(
                db,
                &key,
                StartGrantWhereInput {
                    grant_key: Some(StringFilter {
                        eq: Some("seed".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateStartGrantInput {
                    label: Some(label.into()),
                },
            )
            .await
            {
                Ok(PredicateUpdateOutcome::Updated(_)) => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }),
        "delete_by_key" => Box::pin(async move {
            match StartGrant::delete_by_key(db, &key).await {
                Ok(true) => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }),
        "rebuild_search_index" => Box::pin(async move {
            StartDoc::rebuild_search_index(db)
                .await
                .map(drop)
                .map_err(error_text)
        }),
        "rebuild_search_document" => Box::pin(async move {
            StartDoc::rebuild_search_document(db, &seed)
                .await
                .map(drop)
                .map_err(error_text)
        }),
        "rebuild_sort_keys" => Box::pin(async move {
            match db
                .rebuild_sort_keys::<StartAddress>(SortKeyRebuildOptions::default())
                .await
            {
                Ok(report) if report.updated == 1 => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }),
        "repository_update" => Box::pin(async move {
            StartOrder::update_by_id(
                db,
                &seed,
                UpdateStartOrderInput {
                    label: Some(label.into()),
                },
            )
            .await
            .map_err(error_text)?
            .map(drop)
            .ok_or_else(|| "not found".to_string())
        }),
        "repository_delete" => Box::pin(async move {
            match StartOrder::delete_by_id(db, &seed).await {
                Ok(true) => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }),
        "graphql_update" => Box::pin(graphql(
            db,
            format!(
                r#"mutation {{ updateStartOrder(id: "seed", input: {{ label: "{label}" }}) {{ success error }} }}"#
            ),
        )),
        "graphql_delete" => Box::pin(graphql(
            db,
            r#"mutation { deleteStartOrder(id: "seed") { success error } }"#.to_string(),
        )),
        "graphql_dependent_delete" => Box::pin(graphql(
            db,
            r#"mutation { deleteStartParent(id: "seed") { success error } }"#.to_string(),
        )),
        "state_machine" => {
            let sql = format!("UPDATE start_orders SET label = '{label}' WHERE id = 'seed'");
            Box::pin(async move {
                db.transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        tx.execute(&sql, &[]).await.map_err(|_| {
                            graphql_orm::graphql::errors::OrmPublicError::forbidden()
                        })?;
                        Ok(())
                    })
                })
                .await
                .map_err(|error| format!("{error:?}"))
            })
        }
        other => unreachable!("{other}"),
    }
}

/// A database whose ORM pool has one connection, so the next `acquire` returns the connection of
/// the write under test, plus independent connections to the same file.
struct Rig {
    db: Database<SqliteBackend>,
    file: Option<PathBuf>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(path) = &self.file {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
            }
        }
    }
}

impl Rig {
    fn new(mut db: Database<SqliteBackend>, file: Option<PathBuf>) -> Self {
        db.set_entity_policy(AllowAll);
        db.set_row_policy(AllowAll);
        Self { db, file }
    }

    async fn file(journal: SqliteJournalMode) -> Self {
        let path = std::env::temp_dir().join(format!(
            "graphql-orm-write-start-{}.sqlite3",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .unwrap()
            .create_if_missing(true)
            .journal_mode(journal)
            .foreign_keys(true)
            .busy_timeout(TIMEOUT);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        Self::new(Database::new(pool), Some(path))
    }

    /// A single-connection in-memory pool the host built itself: closing its connection loses
    /// the database. SQLx closes a connection when an `acquire` is dropped during its ping, so
    /// such a host turns the ping off.
    async fn raw_memory() -> Self {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .test_before_acquire(false)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        Self::new(Database::new(pool), None)
    }

    async fn shared_memory(connections: u32) -> Self {
        let options = graphql_orm::db::ConnectionOptions {
            max_connections: Some(connections),
        };
        let db = Database::connect_sqlite_with_options("sqlite::memory:", options)
            .await
            .unwrap();
        Self::new(db, None)
    }

    fn pool(&self) -> &SqlitePool {
        self.db.pool()
    }

    /// One more connection to the same database file, outside the ORM pool.
    async fn other(&self, busy_timeout: Duration) -> SqlitePool {
        let options = self.pool().connect_options().as_ref().clone();
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.busy_timeout(busy_timeout))
            .await
            .unwrap()
    }

    async fn schema(&self) {
        let plan = self
            .db
            .schema()
            .plan_migration_to_entities(
                "write-start",
                "write start",
                &[
                    StartOrder::metadata(),
                    StartLine::metadata(),
                    StartGrant::metadata(),
                    StartDoc::metadata(),
                    StartAddress::metadata(),
                    StartParent::metadata(),
                    StartChild::metadata(),
                ],
            )
            .await
            .unwrap();
        self.db
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE side_log (note TEXT NOT NULL)")
            .execute(self.pool())
            .await
            .unwrap();
        // `rollback` ends the whole transaction inside SQLite; `abort` fails one statement and
        // leaves the transaction open. Dependent deletes refuse tables that carry a trigger.
        for table in [
            "start_orders",
            "start_lines",
            "start_grants",
            "start_addresses",
        ] {
            for (label, action) in [("rollback", "ROLLBACK"), ("abort", "ABORT")] {
                for (event, row) in [("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")] {
                    let key = if table == "start_grants" {
                        "grant_key"
                    } else {
                        "id"
                    };
                    let seed = if event == "INSERT" {
                        format!("AND NEW.{key} <> 'seed'")
                    } else {
                        String::new()
                    };
                    sqlx::raw_sql(&format!(
                        "CREATE TRIGGER {table}_{event}_{label} BEFORE {event} ON {table}
                         WHEN {row}.label = '{label}' {seed}
                         BEGIN SELECT RAISE({action}, 'refused'); END"
                    ))
                    .execute(self.pool())
                    .await
                    .unwrap();
                }
            }
        }
    }

    /// Reset to one `seed` row per table. Rows a write only deletes or recomputes carry `label`.
    async fn seed(&self, write: &str, label: &str) {
        let seeded = match write {
            "delete_by_key"
            | "repository_delete"
            | "graphql_delete"
            | "graphql_dependent_delete"
            | "rebuild_sort_keys" => label,
            _ => "old",
        };
        for table in [
            "start_lines",
            "start_orders",
            "start_grants",
            "start_children",
            "start_parents",
        ] {
            sqlx::raw_sql(&format!(
                "UPDATE {table} SET label = 'old'; DELETE FROM {table}"
            ))
            .execute(self.pool())
            .await
            .unwrap();
        }
        sqlx::raw_sql(&format!(
            "DELETE FROM start_docs; DELETE FROM side_log;
             DROP TRIGGER IF EXISTS refuse_dependents;
             UPDATE start_addresses SET label = 'old'; DELETE FROM start_addresses;
             INSERT INTO start_orders (id, version, label) VALUES ('seed', 0, '{seeded}');
             INSERT INTO start_grants (tenant_id, grant_key, label) VALUES ('t', 'seed', '{seeded}');
             INSERT INTO start_parents (id, label) VALUES ('seed', 'old');
             INSERT INTO start_children (id, parent_id, label) VALUES ('seed', 'seed', '{seeded}');
             INSERT INTO start_docs (id, label) VALUES ('seed', 'searchable words');
             INSERT INTO start_addresses (id, label, address) VALUES ('seed', '{seeded}', '192.0.2.1');"
        ))
        .execute(self.pool())
        .await
        .unwrap();
        if write == "graphql_dependent_delete" && label != "ok" {
            sqlx::raw_sql(
                "CREATE TRIGGER refuse_dependents BEFORE DELETE ON start_children
                 BEGIN SELECT 1; END",
            )
            .execute(self.pool())
            .await
            .unwrap();
        }
    }

    /// The ORM pool's only connection is out of any transaction, holds no lock, enforces foreign
    /// keys, and still rolls back a later transaction that is dropped.
    async fn assert_clean(&self, observer: Option<&SqlitePool>, what: &str) {
        let mut connection = tokio::time::timeout(TIMEOUT, self.pool().acquire())
            .await
            .unwrap_or_else(|_| panic!("{what}: the connection never came back"))
            .unwrap();
        assert!(!connection.is_in_transaction(), "{what}: open transaction");
        if let Some(observer) = observer {
            let free = observer
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap_or_else(|error| panic!("{what}: write lock still held: {error}"));
            free.rollback().await.unwrap();
        }
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1, "{what}: foreign keys stayed off");
        // SQLite itself also has no transaction open, and SQLx still honours a dropped guard.
        let mut dropped = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("CREATE TABLE dropped_probe (id INTEGER)")
            .execute(&mut *dropped)
            .await
            .unwrap();
        drop(dropped);
        let survived: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name = 'dropped_probe'")
                .fetch_one(&mut *connection)
                .await
                .unwrap();
        assert_eq!(survived, 0, "{what}: a later dropped transaction was kept");
        let reopened = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
        reopened.rollback().await.unwrap();
    }
}

/// Poll `future` at most `polls` times, then drop it.
pub(super) async fn cancel_after<F: Future>(polls: usize, future: F) -> Option<F::Output> {
    let mut future = Box::pin(future);
    let mut left = polls;
    std::future::poll_fn(move |cx| {
        if left == 0 {
            return Poll::Ready(None);
        }
        left -= 1;
        future.as_mut().poll(cx).map(Some)
    })
    .await
}

fn is_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| matches!(code.as_ref(), "5" | "261" | "517"))
}

/// Start `write` while another connection holds the write lock: it must still be waiting after
/// another writer timed out on the same lock, and succeed once the lock is free.
async fn assert_waits<F>(rig: &Rig, what: &str, write: F)
where
    F: Future<Output = Result<(), String>> + Send + 'static,
{
    let holder_pool = rig.other(TIMEOUT).await;
    let probe_pool = rig.other(Duration::from_millis(100)).await;
    let mut holder = holder_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("CREATE TABLE IF NOT EXISTS holder_log (id INTEGER)")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("INSERT INTO holder_log VALUES (1)")
        .execute(&mut *holder)
        .await
        .unwrap();

    let mut task = tokio::spawn(write);
    let deadline = Instant::now() + TIMEOUT;
    while rig.pool().num_idle() > 0 && !task.is_finished() {
        assert!(Instant::now() < deadline, "{what}: never started");
        tokio::task::yield_now().await;
    }
    let early = tokio::select! {
        biased;
        result = &mut task => Some(result.unwrap()),
        probe = probe_pool.begin_with("BEGIN IMMEDIATE") => {
            let error = probe.expect_err("the holder still owns the write lock");
            assert!(is_busy(&error), "{error}");
            None
        }
    };
    assert!(
        early.is_none(),
        "{what}: ended behind another writer: {early:?}"
    );
    holder.commit().await.unwrap();
    tokio::time::timeout(TIMEOUT, task)
        .await
        .unwrap_or_else(|_| panic!("{what}: still waiting on a free lock"))
        .unwrap()
        .unwrap_or_else(|error| panic!("{what}: {error}"));
}

/// What a hook does through its own context before anything else.
#[derive(Clone)]
enum HookStep {
    /// Read a row through the hook's context.
    Read,
    /// Write through another pool.
    SideWrite(SqlitePool),
    /// Write on the raw connection of the hook's context.
    RawWrite,
}

#[derive(Clone)]
struct Hook {
    steps: Vec<HookStep>,
    errors: Arc<Mutex<Vec<String>>>,
}

impl Hook {
    fn new(steps: Vec<HookStep>) -> Self {
        Self {
            steps,
            errors: Arc::default(),
        }
    }
}

impl MutationHook<SqliteBackend> for Hook {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        context: &'a mut MutationContext<'_, SqliteBackend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase != MutationPhase::Before {
                return Ok(());
            }
            for step in &self.steps {
                let result = match step {
                    HookStep::Read => context
                        .fetch_rows("SELECT COUNT(*) FROM start_orders", &[])
                        .await
                        .map(drop),
                    HookStep::SideWrite(pool) => {
                        sqlx::query("INSERT INTO side_log VALUES ('side')")
                            .execute(pool)
                            .await
                            .map(drop)
                    }
                    HookStep::RawWrite => match context.executor() {
                        Ok(connection) => sqlx::query("INSERT INTO side_log VALUES ('raw')")
                            .execute(connection)
                            .await
                            .map(drop),
                        Err(error) => Err(error),
                    },
                };
                if let Err(error) = result {
                    self.errors.lock().unwrap().push(error.to_string());
                    return Err(async_graphql::Error::new(error.to_string()));
                }
            }
            Ok(())
        })
    }
}

fn with_hook(
    db: &Database<SqliteBackend>,
    steps: Vec<HookStep>,
) -> (Database<SqliteBackend>, Hook) {
    let hook = Hook::new(steps);
    let mut db = db.clone();
    db.set_mutation_hook(hook.clone());
    (db, hook)
}

async fn side_rows(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM side_log")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_write_waits_behind_another_writer() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        for write in WRITES {
            // A `Before` hook that reads first gives every create a read to upgrade from.
            for reading_hook in [false, true] {
                rig.seed(write, "ok").await;
                let db = if reading_hook {
                    with_hook(&rig.db, vec![HookStep::Read]).0
                } else {
                    rig.db.clone()
                };
                let what = format!("{write} ({journal:?}, reading hook: {reading_hook})");
                assert_waits(&rig, &what, async move { run(&db, write, "ok").await }).await;
            }
        }
    }
}

fn legacy_statements(table: &str) -> Vec<String> {
    vec![
        "PRAGMA foreign_keys = OFF".into(),
        format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY)"),
        "PRAGMA foreign_keys = ON".into(),
    ]
}

async fn apply_legacy(pool: &SqlitePool, table: &str) -> Result<(), String> {
    <SqliteBackend as MigrationBackend>::apply_migration_statements_transactionally(
        pool,
        table,
        "legacy",
        &legacy_statements(table),
        None,
        true,
    )
    .await
    .map(drop)
    .map_err(error_text)
}

/// A plan that creates the table of [`StartNote`].
async fn plan_owned(pool: &SqlitePool) -> OwnedPlannedMigration {
    let target = RuntimeSchema::from_static_entities(&[StartNote::metadata()])
        .unwrap()
        .validate()
        .unwrap()
        .physical_schema::<SqliteBackend>(RuntimeMigrationLimits::default())
        .unwrap();
    Database::<SqliteBackend>::new(pool.clone())
        .schema()
        .plan_owned_migration(
            "owned",
            "owned",
            &target,
            &ManagedTableSet::new(["start_notes".into()]).unwrap(),
            PlanOptions::strict(),
        )
        .await
        .unwrap()
}

async fn apply_owned(pool: &SqlitePool, plan: &OwnedPlannedMigration) -> Result<(), String> {
    Database::<SqliteBackend>::new(pool.clone())
        .schema()
        .apply_owned_migration(plan, ApplyOptions::default())
        .await
        .map(drop)
        .map_err(|error| format!("{error:?}"))
}

/// A composite-unique rebuild, optionally after the `ADD COLUMN` it needs.
fn rebuild_statements(add_column: bool) -> Vec<String> {
    let second = if add_column { "extra" } else { "id" };
    let mut statements = Vec::new();
    if add_column {
        statements.push("ALTER TABLE staged ADD COLUMN extra TEXT".to_string());
    }
    statements.extend(render_migration_step(
        DatabaseBackend::Sqlite,
        &MigrationStep::SetCompositeUniques {
            table_name: "staged".into(),
            before: vec![],
            after: vec![vec!["name".into(), second.into()]],
        },
    ));
    statements
}

const STAGED_TABLE: &str = "CREATE TABLE staged (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL)";

const OLD_HISTORY: &str = "DROP TABLE IF EXISTS __graphql_orm_migrations;
     CREATE TABLE __graphql_orm_migrations (version TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
     INSERT INTO __graphql_orm_migrations VALUES ('old', 'then');";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migrations_wait_behind_another_writer() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        sqlx::raw_sql(STAGED_TABLE)
            .execute(rig.pool())
            .await
            .unwrap();

        for history in ["create", "upgrade"] {
            if history == "upgrade" {
                sqlx::raw_sql(OLD_HISTORY)
                    .execute(rig.pool())
                    .await
                    .unwrap();
            }
            let pool = rig.pool().clone();
            assert_waits(
                &rig,
                &format!("history {history} ({journal:?})"),
                async move {
                    <SqliteBackend as MigrationBackend>::prepare_migration_runtime(&pool)
                        .await
                        .map_err(error_text)
                },
            )
            .await;
        }

        let pool = rig.pool().clone();
        assert_waits(&rig, &format!("legacy apply ({journal:?})"), async move {
            apply_legacy(&pool, "legacy_waits").await
        })
        .await;

        let pool = rig.pool().clone();
        let plan = plan_owned(&pool).await;
        assert_waits(&rig, &format!("owned apply ({journal:?})"), async move {
            apply_owned(&pool, &plan).await
        })
        .await;

        for add_column in [false, true] {
            let pool = rig.pool().clone();
            let what = format!("rebuild preflight ({journal:?}, ADD COLUMN: {add_column})");
            assert_waits(&rig, &what, async move {
                <SqliteBackend as MigrationBackend>::preflight_migration_statements(
                    &pool,
                    &rebuild_statements(add_column),
                )
                .await
                .map_err(error_text)
            })
            .await;
        }
        let columns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('staged')")
            .fetch_one(rig.pool())
            .await
            .unwrap();
        assert_eq!(columns, 2, "the preflight keeps nothing");
    }
}

/// Reading the migration state neither waits for a writer nor needs a writable database.
#[tokio::test]
async fn migration_state_reads_take_no_write_lock() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        let impatient = Database::<SqliteBackend>::new(rig.other(Duration::ZERO).await);
        let holder_pool = rig.other(TIMEOUT).await;
        let mut holder = holder_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("INSERT INTO side_log VALUES ('holder')")
            .execute(&mut *holder)
            .await
            .unwrap();
        assert_eq!(
            impatient
                .schema()
                .current_version()
                .await
                .unwrap()
                .as_deref(),
            Some("write-start"),
            "{journal:?}"
        );
        holder.rollback().await.unwrap();

        let read_only = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(rig.file.as_ref().unwrap())
                    .read_only(true),
            )
            .await
            .unwrap();
        assert_eq!(
            Database::<SqliteBackend>::new(read_only)
                .schema()
                .current_version()
                .await
                .unwrap()
                .as_deref(),
            Some("write-start"),
            "{journal:?}"
        );
    }
}

/// A write dropped while SQLite still waits for another writer's lock never keeps the lock it
/// gets afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_dropped_while_waiting_for_the_lock_never_keep_it() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        let observer = rig.other(Duration::ZERO).await;
        let probe = rig.other(Duration::from_millis(20)).await;
        for write in WRITES.into_iter().chain(["legacy apply"]) {
            rig.seed(write, "ok").await;
            let holder = observer.begin_with("BEGIN IMMEDIATE").await.unwrap();
            let db = rig.db.clone();
            let task = tokio::spawn(async move {
                match write {
                    "legacy apply" => apply_legacy(db.pool(), "legacy_dropped").await,
                    _ => run(&db, write, "ok").await,
                }
            });
            let deadline = Instant::now() + TIMEOUT;
            while rig.pool().num_idle() > 0 {
                assert!(Instant::now() < deadline, "{write}: never started");
                tokio::task::yield_now().await;
            }
            probe
                .begin_with("BEGIN IMMEDIATE")
                .await
                .expect_err("the holder still owns the write lock");
            let what = format!("{write} dropped while waiting ({journal:?})");
            assert!(!task.is_finished(), "{what}: ended behind another writer");
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled(), "{what}");
            holder.rollback().await.unwrap();
            rig.assert_clean(Some(&observer), &what).await;
        }
    }
}

async fn sweep(rig: &Rig, observer: Option<&SqlitePool>, context: &str) {
    for write in WRITES {
        for label in ["ok", "abort", "rollback"] {
            // Neither search rebuild writes to a table that can carry a trigger.
            if label != "ok" && write.starts_with("rebuild_search") {
                continue;
            }
            // A dependent delete fails by refusing a trigger, so none can end its transaction.
            if label == "rollback" && write == "graphql_dependent_delete" {
                continue;
            }
            let what = format!("{write} writing {label} ({context})");
            let mut cancelled = 0;
            for polls in 1.. {
                assert!(polls < 2_000, "{what}: never finished");
                rig.seed(write, label).await;
                let outcome = cancel_after(polls, run(&rig.db, write, label)).await;
                let finished = outcome.is_some();
                if let Some(result) = outcome {
                    assert_eq!(result.is_ok(), label == "ok", "{what}: {result:?}");
                    if let Some(observer) = observer {
                        // Without waiting for the ORM pool: the write released its lock itself.
                        let free = observer.begin_with("BEGIN IMMEDIATE").await;
                        free.unwrap_or_else(|error| {
                            panic!("{what}: returned while holding the lock: {error}")
                        })
                        .rollback()
                        .await
                        .unwrap();
                    }
                } else {
                    cancelled += 1;
                }
                rig.assert_clean(observer, &format!("{what}, dropped after {polls} polls"))
                    .await;
                if finished {
                    break;
                }
            }
            assert!(cancelled > 0, "{what}: no wake to cancel at");
        }
    }
}

#[tokio::test]
async fn cancelled_and_failed_writes_return_clean_connections_on_files() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        let observer = rig.other(Duration::ZERO).await;
        sweep(&rig, Some(&observer), &format!("{journal:?}")).await;
    }
}

/// Closing the connection would lose a raw in-memory database, so every case must recover it.
#[tokio::test]
async fn cancelled_and_failed_writes_keep_in_memory_databases() {
    for (context, rig) in [
        ("raw memory", Rig::raw_memory().await),
        ("shared memory", Rig::shared_memory(1).await),
    ] {
        rig.schema().await;
        sweep(&rig, None, context).await;
    }
}

/// Refuses a write in its `After` hook, and arms the gate in [`failed_writes_await_their_rollback`].
struct RefuseLate(Arc<AtomicBool>);

impl MutationHook<SqliteBackend> for RefuseLate {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _context: &'a mut MutationContext<'_, SqliteBackend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase == MutationPhase::After {
                self.0.store(true, Ordering::SeqCst);
                return Err(async_graphql::Error::new("refused late"));
            }
            Ok(())
        })
    }
}

/// A failed write returns only after SQLite has rolled it back. SQLite's rollback hook holds the
/// rollback open meanwhile, so this depends on no timing: a write that only queued its rollback
/// would return in the same poll.
#[tokio::test]
async fn failed_writes_await_their_rollback() {
    let rig = Rig::file(SqliteJournalMode::Wal).await;
    rig.schema().await;
    let observer = rig.other(Duration::ZERO).await;
    let armed = Arc::new(AtomicBool::new(false));
    let mut db = rig.db.clone();
    db.set_mutation_hook(RefuseLate(armed.clone()));
    for write in WRITES {
        // These run no mutation hook.
        if write.starts_with("rebuild_") || write == "state_machine" {
            continue;
        }
        rig.seed(write, "ok").await;
        let (started, mut rolling_back) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let gate = armed.clone();
        rig.pool()
            .acquire()
            .await
            .unwrap()
            .lock_handle()
            .await
            .unwrap()
            .set_rollback_hook(move || {
                if gate.swap(false, Ordering::SeqCst) {
                    let _ = started.send(());
                    let _ = released.recv();
                }
            });
        let mut running = run(&db, write, "ok");
        tokio::time::timeout(TIMEOUT, async {
            tokio::select! {
                biased;
                result = &mut running => {
                    panic!("{write}: returned before its rollback ended: {result:?}")
                }
                _ = rolling_back.recv() => {}
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{write}: never rolled back"));
        release.send(()).unwrap();
        running.await.expect_err("the hook refuses the write");
        // Without waiting for the ORM pool: the lock is already free.
        let free = observer.begin_with("BEGIN IMMEDIATE").await;
        free.unwrap_or_else(|error| panic!("{write}: {error}"))
            .rollback()
            .await
            .unwrap();
        rig.assert_clean(Some(&observer), write).await;
    }
}

/// A full database can end the transaction inside SQLite, like `RAISE(ROLLBACK)`.
#[tokio::test]
async fn writes_that_fill_the_database_return_clean_connections() {
    let big = "x".repeat(200_000);
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        let observer = rig.other(Duration::ZERO).await;
        for write in [
            "insert",
            "insert_many",
            "graphql_create",
            "graphql_nested_create",
            "insert_if_absent",
            "composite_insert",
            "compare_and_swap",
            "update_by_key",
            "update_if",
            "graphql_update",
        ] {
            rig.seed(write, "old").await;
            let pages: i64 = sqlx::query_scalar("PRAGMA page_count")
                .fetch_one(rig.pool())
                .await
                .unwrap();
            sqlx::raw_sql(&format!("PRAGMA max_page_count = {}", pages + 2))
                .execute(rig.pool())
                .await
                .unwrap();
            let error = run(&rig.db, write, &big)
                .await
                .expect_err("the database is full");
            sqlx::raw_sql("PRAGMA max_page_count = 1000000")
                .execute(rig.pool())
                .await
                .unwrap();
            let what = format!("{write} on a full database ({journal:?})");
            assert!(!error.contains("locked"), "{what}: {error}");
            rig.assert_clean(Some(&observer), &what).await;
        }
    }
}

#[tokio::test]
async fn cancelled_migrations_return_clean_connections() {
    for (context, rig) in [
        ("WAL", Rig::file(SqliteJournalMode::Wal).await),
        ("DELETE", Rig::file(SqliteJournalMode::Delete).await),
        ("raw memory", Rig::raw_memory().await),
    ] {
        sqlx::raw_sql(&format!("CREATE TABLE keep (id INTEGER); {STAGED_TABLE}"))
            .execute(rig.pool())
            .await
            .unwrap();
        let observer = match rig.file {
            Some(_) => Some(rig.other(Duration::ZERO).await),
            None => None,
        };
        for step in [
            "history create",
            "history upgrade",
            "legacy apply",
            "legacy failure",
            "owned apply",
            "rebuild preflight",
        ] {
            for polls in 1.. {
                assert!(polls < 2_000, "{step}: never finished");
                let what = format!("{step}, dropped after {polls} polls ({context})");
                let setup = match step {
                    "history create" => "DROP TABLE IF EXISTS __graphql_orm_migrations",
                    "history upgrade" => OLD_HISTORY,
                    _ => {
                        "DELETE FROM __graphql_orm_migrations; DROP TABLE IF EXISTS legacy_t; \
                          DROP TABLE IF EXISTS start_notes"
                    }
                };
                sqlx::raw_sql(setup).execute(rig.pool()).await.unwrap();
                let pool = rig.pool();
                let plan = match step {
                    "owned apply" => Some(plan_owned(pool).await),
                    _ => None,
                };
                let outcome = cancel_after(polls, async {
                    match step {
                        "history create" | "history upgrade" => {
                            <SqliteBackend as MigrationBackend>::prepare_migration_runtime(pool)
                                .await
                                .map_err(error_text)
                        }
                        "legacy apply" => apply_legacy(pool, "legacy_t").await,
                        "owned apply" => apply_owned(pool, plan.as_ref().unwrap()).await,
                        // The table exists, so the migration fails inside its transaction.
                        "legacy failure" => match apply_legacy(pool, "keep").await {
                            Ok(()) => Err("a failing migration was applied".into()),
                            Err(_) => Ok(()),
                        },
                        _ => <SqliteBackend as MigrationBackend>::preflight_migration_statements(
                            pool,
                            &rebuild_statements(true),
                        )
                        .await
                        .map_err(error_text),
                    }
                })
                .await;
                rig.assert_clean(observer.as_ref(), &what).await;
                if let Some(result) = outcome {
                    result.unwrap_or_else(|error| panic!("{what}: {error}"));
                    break;
                }
            }
        }
        let kept: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name = 'keep'")
                .fetch_one(rig.pool())
                .await
                .unwrap();
        assert_eq!(kept, 1, "{context}: the database was lost");
    }
}

/// A migration that runs out of patience restores foreign keys before its connection is reused.
#[tokio::test]
async fn timed_out_migrations_restore_foreign_keys() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        <SqliteBackend as MigrationBackend>::prepare_migration_runtime(rig.pool())
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE parents (id INTEGER PRIMARY KEY);
             CREATE TABLE children (parent_id INTEGER REFERENCES parents (id));",
        )
        .execute(rig.pool())
        .await
        .unwrap();
        let impatient = rig.other(Duration::ZERO).await;
        let holder = rig.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let error = apply_legacy(&impatient, "late").await.unwrap_err();
        assert!(error.contains("locked"), "{journal:?}: {error}");
        holder.rollback().await.unwrap();
        sqlx::query("INSERT INTO children VALUES (999)")
            .execute(&impatient)
            .await
            .expect_err("foreign keys are enforced again");
        apply_legacy(&impatient, "late").await.unwrap();
    }
}

/// A `Before` hook on a create may write through another connection, as long as nothing has run
/// on its own context yet.
#[tokio::test]
async fn before_hooks_on_creates_may_write_through_another_connection() {
    for (context, rig) in [
        ("WAL", Rig::file(SqliteJournalMode::Wal).await),
        ("DELETE", Rig::file(SqliteJournalMode::Delete).await),
        ("shared memory", Rig::shared_memory(3).await),
    ] {
        rig.schema().await;
        let side = match rig.file {
            Some(_) => rig.other(Duration::ZERO).await,
            None => rig.pool().clone(),
        };
        let (db, hook) = with_hook(&rig.db, vec![HookStep::SideWrite(side.clone())]);
        for write in CREATES {
            // Later rows run their hooks after the first insert, which holds the lock.
            if matches!(write, "insert_many" | "graphql_nested_create") {
                continue;
            }
            rig.seed(write, "ok").await;
            tokio::time::timeout(TIMEOUT, run(&db, write, "ok"))
                .await
                .unwrap_or_else(|_| panic!("{write} ({context}): hung"))
                .unwrap_or_else(|error| {
                    panic!("{write} ({context}): {error} {:?}", hook.errors.lock())
                });
            assert_eq!(side_rows(&side).await, 1, "{write} ({context})");
        }
    }
}

/// Once a hook has used its own context, the write holds the lock: a write through another
/// connection fails after that connection's busy timeout, and nothing stays locked.
#[tokio::test]
async fn side_writes_after_using_the_context_fail_with_a_busy_error() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        let observer = rig.other(Duration::ZERO).await;
        let side = rig.other(Duration::from_millis(50)).await;
        for first in [HookStep::Read, HookStep::RawWrite] {
            let (db, hook) = with_hook(&rig.db, vec![first, HookStep::SideWrite(side.clone())]);
            for write in CREATES {
                rig.seed(write, "ok").await;
                let what = format!("{write} ({journal:?})");
                tokio::time::timeout(TIMEOUT, run(&db, write, "ok"))
                    .await
                    .unwrap_or_else(|_| panic!("{what}: hung"))
                    .expect_err("the hook's side write cannot get the lock");
                let errors = std::mem::take(&mut *hook.errors.lock().unwrap());
                assert!(
                    matches!(errors.as_slice(), [error] if error.contains("database is locked")),
                    "{what}: {errors:?}"
                );
                rig.assert_clean(Some(&observer), &what).await;
                assert_eq!(side_rows(rig.pool()).await, 0, "{what}");
            }
        }
    }
}

/// In a shared in-memory database the second connection waits until the first one ends, however
/// long that takes. Dropping the request ends it, and the database stays usable.
#[tokio::test]
async fn dropping_a_self_blocked_shared_memory_write_releases_it() {
    let rig = Rig::shared_memory(3).await;
    rig.schema().await;
    rig.seed("insert", "ok").await;
    let (db, _hook) = with_hook(
        &rig.db,
        vec![HookStep::Read, HookStep::SideWrite(rig.pool().clone())],
    );
    tokio::time::timeout(Duration::from_millis(200), run(&db, "insert", "ok"))
        .await
        .expect_err("the hook waits for its own write");
    for attempt in 0..3 {
        rig.seed("insert", "ok").await;
        tokio::time::timeout(TIMEOUT, run(&rig.db, "insert", "ok"))
            .await
            .unwrap_or_else(|_| panic!("attempt {attempt}: still blocked"))
            .unwrap();
    }
}

/// The raw connection joins the write's transaction, also when it is used first.
#[tokio::test]
async fn raw_hook_statements_commit_and_roll_back_with_the_write() {
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        let observer = rig.other(Duration::ZERO).await;
        for steps in [
            vec![HookStep::RawWrite],
            vec![HookStep::RawWrite, HookStep::Read],
            vec![HookStep::Read, HookStep::RawWrite],
        ] {
            let (db, _hook) = with_hook(&rig.db, steps);
            for (label, rows) in [("ok", 1), ("abort", 0), ("rollback", 0)] {
                rig.seed("insert", label).await;
                let result = run(&db, "insert", label).await;
                assert_eq!(result.is_ok(), label == "ok", "{result:?}");
                assert_eq!(side_rows(rig.pool()).await, rows, "{label} ({journal:?})");
                rig.assert_clean(Some(&observer), label).await;
            }
        }
    }
}

/// A hook that gives up on its own statement while that waits for the lock leaves the write
/// usable: the next statement takes the lock again.
#[tokio::test]
async fn a_hook_may_abandon_a_statement_that_waits_for_the_lock() {
    struct Impatient {
        waiting: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        released: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    }
    impl MutationHook<SqliteBackend> for Impatient {
        fn on_mutation<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            context: &'a mut MutationContext<'_, SqliteBackend>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if event.phase == MutationPhase::Before {
                    tokio::time::timeout(
                        Duration::from_millis(50),
                        context.fetch_rows("SELECT 1", &[]),
                    )
                    .await
                    .map(drop)
                    .expect_err("another connection holds the lock");
                    // No transaction is open now, so a raw statement would commit on its own.
                    assert!(context.executor().is_err());
                    self.waiting
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send(())
                        .unwrap();
                    let released = self.released.lock().await.take().unwrap();
                    released.await.unwrap();
                }
                Ok(())
            })
        }
    }
    for journal in JOURNALS {
        let rig = Rig::file(journal).await;
        rig.schema().await;
        rig.seed("insert", "ok").await;
        let observer = rig.other(Duration::ZERO).await;
        let holder = observer.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let (waiting_tx, waiting) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let mut db = rig.db.clone();
        db.set_mutation_hook(Impatient {
            waiting: Mutex::new(Some(waiting_tx)),
            released: tokio::sync::Mutex::new(Some(released)),
        });
        let write = tokio::spawn(async move { run(&db, "insert", "ok").await });
        waiting.await.unwrap();
        holder.rollback().await.unwrap();
        release.send(()).unwrap();
        write.await.unwrap().unwrap();
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM start_orders WHERE id = 'new'")
            .fetch_one(&observer)
            .await
            .unwrap();
        assert_eq!(rows, 1, "{journal:?}");
        rig.assert_clean(Some(&observer), "abandoned hook statement")
            .await;
    }
}
