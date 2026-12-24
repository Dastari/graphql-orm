//! A plan that creates a SQLite append-only table reserves every name with
//! `CREATE`, so a name that is taken fails the whole migration (#1725).
// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

use graphql_orm::graphql::orm::render_migration_step;
use graphql_orm::prelude::*;
use graphql_orm::sqlx;

type Row = (String, String, String, Option<String>);
type History = (String, Option<String>, Option<String>);

const EVENTS: [&str; 4] = [
    "CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, label TEXT NOT NULL)",
    "CREATE INDEX \"idx_events_label\" ON \"events\" (\"label\")",
    "CREATE TRIGGER graphql_orm_append_only_events_update BEFORE UPDATE ON events BEGIN SELECT RAISE(ABORT, 'append-only entity'); END",
    "CREATE TRIGGER graphql_orm_append_only_events_delete BEFORE DELETE ON events BEGIN SELECT RAISE(ABORT, 'append-only entity'); END",
];
const CONTEXT: &str =
    "CREATE TABLE __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL)";
/// What a new purge-enabled table plans. Every such table shares the context.
const SHARED_CONTEXT: &str = "CREATE TABLE IF NOT EXISTS __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL)";
const DESTRUCTIVE: fn() -> ApplyOptions = || ApplyOptions {
    allow_destructive: true,
    ..ApplyOptions::default()
};

struct Files(Vec<std::path::PathBuf>);
impl Drop for Files {
    fn drop(&mut self) {
        for path in &self.0 {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
            }
        }
    }
}

/// A file database and a second, independent pool on the same file.
async fn databases() -> (Database<SqliteBackend>, sqlx::SqlitePool, Files) {
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-create-only-{}.db",
        graphql_orm::uuid::Uuid::new_v4()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let database = Database::<SqliteBackend>::connect_sqlite(&url)
        .await
        .unwrap();
    let other = sqlx::SqlitePool::connect(&url).await.unwrap();
    (database, other, Files(vec![path]))
}

fn table(name: &str, append_only: bool, retention_purge: bool) -> TableModel {
    let column = |name: &str, is_primary_key| ColumnModel {
        name: name.into(),
        sql_type: "TEXT".into(),
        spatial: None,
        nullable: false,
        is_primary_key,
        is_unique: false,
        default: None,
    };
    TableModel {
        entity_name: name.into(),
        table_name: name.into(),
        primary_key: "id".into(),
        primary_keys: vec!["id".into()],
        default_sort: "id".into(),
        columns: vec![column("id", true), column("label", false)],
        indexes: if name == "events" {
            vec![IndexDef::new("idx_events_label", &["label"])]
        } else {
            vec![]
        },
        composite_unique_indexes: vec![],
        foreign_keys: vec![],
        search_indexes: vec![],
        append_only,
        retention_purge,
        check_constraints: vec![],
    }
}

fn schema(tables: impl IntoIterator<Item = TableModel>) -> SchemaModel {
    SchemaModel {
        extensions: vec![],
        tables: tables.into_iter().collect(),
    }
}

async fn run(pool: &sqlx::SqlitePool, sql: &str) {
    sqlx::query(sql)
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn catalog(pool: &sqlx::SqlitePool) -> Vec<Row> {
    // The runner prepares its own history table before the migration.
    sqlx::query_as(
        "SELECT type, name, tbl_name, sql FROM sqlite_master
         WHERE tbl_name <> '__graphql_orm_migrations' ORDER BY type, name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn history(pool: &sqlx::SqlitePool) -> Vec<History> {
    sqlx::query_as(
        "SELECT version, plan_hash, applied_at FROM __graphql_orm_migrations ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Plan from the live schema, leaving tables the target does not declare alone.
async fn plan(
    database: &Database<SqliteBackend>,
    version: &str,
    target: &SchemaModel,
) -> graphql_orm::Result<PlannedMigration> {
    let target = SchemaTarget {
        schema: target.clone(),
        rls: RlsSchemaModel { entities: vec![] },
    };
    database
        .schema()
        .plan_schema_target_with_options(
            version,
            "create-only test",
            &target,
            PlanOptions::managed_tables_only(),
        )
        .await
        .map(|planned| {
            // SQLite plans no RLS statements, so both plans carry one fingerprint.
            assert_eq!(planned.statements, planned.migration.statements);
            assert_eq!(planned.plan_hash, planned.migration.plan_hash);
            planned.migration
        })
}

async fn apply(
    database: &Database<SqliteBackend>,
    plan: &PlannedMigration,
) -> graphql_orm::Result<AppliedMigrationReport> {
    database
        .schema()
        .apply_migration(plan, ApplyOptions::default())
        .await
}

/// A database with one recorded migration, so a refusal has history to keep.
async fn seeded() -> (Database<SqliteBackend>, sqlx::SqlitePool, Files) {
    let (database, other, files) = databases().await;
    let host = plan(&database, "v0", &schema([table("host_rows", false, false)]))
        .await
        .unwrap();
    apply(&database, &host).await.unwrap();
    run(
        database.pool(),
        "INSERT INTO host_rows VALUES ('1', 'kept')",
    )
    .await;
    (database, other, files)
}

/// Apply rendered statements without a plan, as a host with migration files does.
async fn apply_statements(
    database: &Database<SqliteBackend>,
    version: &str,
    statements: &[String],
) -> graphql_orm::Result<()> {
    let statements = statements
        .iter()
        .map(|sql| &*sql.clone().leak())
        .collect::<Vec<&'static str>>();
    database
        .apply_migrations(&[Migration {
            version: version.to_owned().leak(),
            description: "statements",
            statements: statements.leak(),
        }])
        .await
}

/// Applying `plan` fails on every apply path, names `object` and changes nothing.
async fn refused(database: &Database<SqliteBackend>, plan: &PlannedMigration, object: &str) {
    let planned = async || apply(database, plan).await.map(|_| ());
    unchanged_after(database, object, planned).await;
    let statements = async || apply_statements(database, &plan.version, &plan.statements).await;
    unchanged_after(database, object, statements).await;
}

async fn unchanged_after(
    database: &Database<SqliteBackend>,
    object: &str,
    migrate: impl AsyncFn() -> graphql_orm::Result<()>,
) {
    let before = (
        catalog(database.pool()).await,
        history(database.pool()).await,
    );
    let error = migrate().await.unwrap_err().to_string();
    assert!(
        error.to_lowercase().contains(&object.to_lowercase()),
        "{object}: {error}"
    );
    let after = (
        catalog(database.pool()).await,
        history(database.pool()).await,
    );
    assert_eq!(before, after, "{object}");
    let kept: Vec<String> = sqlx::query_scalar("SELECT label FROM host_rows")
        .fetch_all(database.pool())
        .await
        .unwrap();
    assert_eq!(kept, ["kept"], "{object}");
}

async fn rejects_changes(pool: &sqlx::SqlitePool, table: &str) {
    run(pool, &format!("INSERT INTO \"{table}\" VALUES ('1', 'a')")).await;
    for sql in [
        format!("UPDATE \"{table}\" SET label = 'b'"),
        format!("DELETE FROM \"{table}\""),
    ] {
        let error = sqlx::query(&sql).execute(pool).await.unwrap_err();
        assert!(error.to_string().contains("append-only entity"), "{error}");
    }
}

#[tokio::test]
async fn a_new_table_plan_only_creates_and_records_its_own_fingerprint() {
    let (database, _other, _files) = seeded().await;
    let target = schema([table("events", true, false)]);
    let planned = plan(&database, "v1", &target).await.unwrap();
    assert_eq!(planned.statements, EVENTS);

    let report = apply(&database, &planned).await.unwrap();
    assert_eq!(report.statements_applied, EVENTS.len());
    rejects_changes(database.pool(), "events").await;
    let recorded = history(database.pool()).await;
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].0, "v1");
    assert_eq!(recorded[1].1.as_deref(), Some(planned.plan_hash.as_str()));

    // Every later start plans the same version against the applied schema.
    for _ in 0..2 {
        let again = plan(&database, "v1", &target).await.unwrap();
        assert!(again.steps.is_empty() && again.statements.is_empty());
        assert!(apply(&database, &again).await.unwrap().already_applied);
        assert_eq!(history(database.pool()).await, recorded);
    }
}

#[tokio::test]
async fn a_deployment_recorded_by_an_earlier_release_starts_unchanged() {
    // The statements earlier releases planned, trigger drops included.
    let earlier = [
        EVENTS[0],
        EVENTS[1],
        "DROP TRIGGER IF EXISTS graphql_orm_append_only_events_update",
        "DROP TRIGGER IF EXISTS graphql_orm_append_only_events_delete",
        EVENTS[2],
        EVENTS[3],
    ];
    let target = schema([table("events", true, false)]);
    let (database, _other, _files) = seeded().await;
    let mut planned = plan(&database, "v1", &target).await.unwrap();
    planned.statements = earlier.map(String::from).to_vec();
    planned.plan_hash = "0123456789abcdef".into();
    apply(&database, &planned).await.unwrap();
    let recorded = (
        catalog(database.pool()).await,
        history(database.pool()).await,
    );

    let again = plan(&database, "v1", &target).await.unwrap();
    assert!(again.steps.is_empty() && again.statements.is_empty());
    assert!(apply(&database, &again).await.unwrap().already_applied);

    // Stages skip a recorded version without comparing its fingerprint.
    let stages = [
        SchemaStage::new("v0", "host", schema([table("host_rows", false, false)])),
        SchemaStage::new("v1", "events", target.clone()),
    ];
    assert!(
        database
            .plan_schema_stages(&stages)
            .await
            .unwrap()
            .is_empty()
    );
    database.apply_schema_stages(&stages).await.unwrap();
    assert_eq!(
        recorded,
        (
            catalog(database.pool()).await,
            history(database.pool()).await
        )
    );
}

/// Every name an append-only table needs, and SQL that takes it on a host object.
const TAKEN: [(&str, &str); 6] = [
    ("events", "CREATE TABLE events (host TEXT)"),
    ("events", "CREATE VIEW events AS SELECT 1 AS host"),
    (
        "idx_events_label",
        "CREATE INDEX idx_events_label ON host_rows (label)",
    ),
    (
        "graphql_orm_append_only_events_update",
        "CREATE TRIGGER graphql_orm_append_only_events_update BEFORE UPDATE ON host_rows BEGIN SELECT 1; END",
    ),
    // The last statement of the plan.
    (
        "graphql_orm_append_only_events_delete",
        "CREATE TRIGGER graphql_orm_append_only_events_delete BEFORE DELETE ON host_rows BEGIN SELECT 1; END",
    ),
    (
        "graphql_orm_append_only_events_delete",
        "CREATE TRIGGER GraphQL_ORM_Append_Only_EVENTS_Delete AFTER INSERT ON host_rows BEGIN SELECT 1; END",
    ),
];

#[tokio::test]
async fn a_name_taken_before_planning_fails_the_migration() {
    // Introspection sees a taken table name, so that plan differs instead.
    for (object, sql) in &TAKEN[1..] {
        let (database, _other, _files) = seeded().await;
        run(database.pool(), sql).await;
        let planned = plan(&database, "v1", &schema([table("events", true, false)]))
            .await
            .unwrap();
        assert_eq!(planned.statements, EVENTS);
        refused(&database, &planned, object).await;
    }
}

#[tokio::test]
async fn a_name_taken_by_another_connection_after_planning_fails_the_migration() {
    for (object, sql) in TAKEN {
        let (database, other, _files) = seeded().await;
        let planned = plan(&database, "v1", &schema([table("events", true, false)]))
            .await
            .unwrap();
        run(&other, sql).await;
        refused(&database, &planned, object).await;
    }
}

#[tokio::test]
async fn schema_targets_stages_and_upgrades_fail_the_same_way() {
    let events = schema([table("events", true, false)]);
    for path in ["target", "stages", "upgrade"] {
        let (database, other, _files) = seeded().await;
        let (object, sql) = TAKEN[4];
        run(&other, sql).await;
        let before = (
            catalog(database.pool()).await,
            history(database.pool()).await,
        );
        let stages = vec![
            SchemaStage::new("v0", "host", schema([table("host_rows", false, false)])),
            SchemaStage::new(
                "v1",
                "events",
                schema([
                    table("host_rows", false, false),
                    table("events", true, false),
                ]),
            ),
        ];
        let error = match path {
            "target" => {
                let target = SchemaTarget {
                    schema: events.clone(),
                    rls: RlsSchemaModel { entities: vec![] },
                };
                let planned = database
                    .schema()
                    .plan_schema_target_with_options(
                        "v1",
                        "events",
                        &target,
                        PlanOptions::managed_tables_only(),
                    )
                    .await
                    .unwrap();
                assert_eq!(planned.statements, EVENTS);
                database
                    .schema()
                    .apply_schema_target(&planned, ApplyOptions::default())
                    .await
                    .unwrap_err()
            }
            "stages" => {
                let planned = database.plan_schema_stages(&stages).await.unwrap();
                assert_eq!(planned[0].plan.statements, EVENTS);
                database.apply_schema_stages(&stages).await.unwrap_err()
            }
            _ => {
                let abi = SchemaAbi::new(stages).unwrap();
                let planned = database.schema().plan_upgrade(&abi, "v1").await.unwrap();
                assert_eq!(planned.stages[0].statements, EVENTS);
                database
                    .schema()
                    .apply_upgrade(&abi, "v1", ApplyOptions::default())
                    .await
                    .unwrap_err()
            }
        };
        assert!(error.to_string().contains(object), "{path}: {error}");
        assert_eq!(
            before,
            (
                catalog(database.pool()).await,
                history(database.pool()).await
            ),
            "{path}"
        );
    }
}

/// Trigger names are global in a SQLite database and lose every character that
/// is not an ASCII letter or digit, so another table can own them.
#[tokio::test]
async fn a_new_table_never_takes_the_triggers_of_another_append_only_table() {
    // A renamed table keeps its triggers under their first names.
    let (database, _other, _files) = seeded().await;
    let target = schema([table("events", true, false)]);
    let planned = plan(&database, "v1", &target).await.unwrap();
    apply(&database, &planned).await.unwrap();
    run(
        database.pool(),
        "ALTER TABLE events RENAME TO events_archive",
    )
    .await;
    run(database.pool(), "DROP INDEX idx_events_label").await;
    let planned = plan(&database, "v2", &target).await.unwrap();
    refused(&database, &planned, "graphql_orm_append_only_events_update").await;
    rejects_changes(database.pool(), "events_archive").await;
    // The way out: create the triggers again under the names for the new table name.
    for action in ["update", "delete"] {
        let sql = EVENTS[if action == "update" { 2 } else { 3 }]
            .replace("only_events", "only_events_archive")
            .replace("ON events ", "ON events_archive ");
        run(
            database.pool(),
            &format!("DROP TRIGGER graphql_orm_append_only_events_{action}"),
        )
        .await;
        run(database.pool(), &sql).await;
    }
    apply(&database, &planned).await.unwrap();
    rejects_changes(database.pool(), "events").await;
    let archive = "UPDATE events_archive SET label = 'b'";
    assert!(sqlx::query(archive).execute(database.pool()).await.is_err());
    let live = introspect_sqlite_schema(&database).await.unwrap();
    for name in ["events", "events_archive"] {
        let table = live.tables.iter().find(|table| table.table_name == name);
        assert!(table.unwrap().append_only, "{name}");
    }

    // Two table names that sanitize to one trigger name.
    let (database, _other, _files) = seeded().await;
    let first = table("note_é", true, false);
    let second = table("note_ü", true, false);
    let planned = plan(&database, "v1", &schema([first.clone()]))
        .await
        .unwrap();
    apply(&database, &planned).await.unwrap();
    let planned = plan(&database, "v2", &schema([first, second]))
        .await
        .unwrap();
    refused(&database, &planned, "graphql_orm_append_only_note___update").await;
    rejects_changes(database.pool(), "note_é").await;

    // One plan creates before it drops, so it cannot replace one with the other.
    let live = introspect_sqlite_schema(&database).await.unwrap();
    let replace = |tables: Vec<TableModel>| {
        schema([table("host_rows", false, false)].into_iter().chain(tables))
    };
    let both_steps = build_migration_plan(
        DatabaseBackend::Sqlite,
        &live,
        &replace(vec![table("note_ü", true, false)]),
    );
    unchanged_after(
        &database,
        "graphql_orm_append_only_note___update",
        async || apply_statements(&database, "v3", &both_steps.statements).await,
    )
    .await;
    for (version, tables) in [("v3", vec![]), ("v4", vec![table("note_ü", true, false)])] {
        let live = introspect_sqlite_schema(&database).await.unwrap();
        let step = build_migration_plan(DatabaseBackend::Sqlite, &live, &replace(tables));
        apply_statements(&database, version, &step.statements)
            .await
            .unwrap();
    }
    rejects_changes(database.pool(), "note_ü").await;
}

#[tokio::test]
async fn maintenance_of_an_existing_table_checks_trigger_ownership() {
    let update = EVENTS[2];
    let delete = EVENTS[3];
    let checked_drop = "SELECT graphql_orm_drop_append_only_triggers('events')";
    let purge_delete = "CREATE TRIGGER graphql_orm_append_only_events_delete BEFORE DELETE ON events WHEN NOT EXISTS (SELECT 1 FROM __graphql_orm_retention_context WHERE table_name = 'events') BEGIN SELECT RAISE(ABORT, 'append-only entity'); END";
    let drop_context = "DROP TABLE IF EXISTS main.__graphql_orm_retention_context";
    let (database, _other, _files) = seeded().await;
    let created = plan(&database, "v1", &schema([table("events", false, false)]))
        .await
        .unwrap();
    apply(&database, &created).await.unwrap();
    for (version, append_only, purge, expected) in [
        ("v2", true, false, vec![checked_drop, update, delete]),
        (
            "v3",
            true,
            true,
            vec![checked_drop, drop_context, CONTEXT, update, purge_delete],
        ),
        ("v4", false, false, vec![checked_drop]),
    ] {
        let target = schema([table("events", append_only, purge)]);
        let planned = plan(&database, version, &target).await.unwrap();
        assert_eq!(planned.statements, expected, "{version}");
        database
            .schema()
            .apply_migration(&planned, DESTRUCTIVE())
            .await
            .unwrap();
        assert!(
            plan(&database, "next", &target)
                .await
                .unwrap()
                .steps
                .is_empty()
        );
    }
}

async fn purge_enabled(database: &Database<SqliteBackend>, name: &str) -> bool {
    introspect_sqlite_schema(database)
        .await
        .unwrap()
        .tables
        .iter()
        .any(|table| table.table_name == name && table.append_only && table.retention_purge)
}

#[tokio::test]
async fn purge_tables_share_one_retention_context() {
    let (database, _other, _files) = seeded().await;
    let target = schema([table("ledger", true, true), table("receipts", true, true)]);
    let planned = plan(&database, "v1", &target).await.unwrap();
    assert!(
        planned
            .statements
            .iter()
            .all(|sql| sql.starts_with("CREATE "))
    );
    apply(&database, &planned).await.unwrap();
    assert_eq!(
        history(database.pool()).await[1].1.as_deref(),
        Some(planned.plan_hash.as_str())
    );

    // A later table uses the one that is there, and its plan does not depend on it.
    let audits = schema([table("audits", true, true)]);
    let planned = plan(&database, "v2", &audits).await.unwrap();
    let from_nothing = build_migration_plan(DatabaseBackend::Sqlite, &schema([]), &audits);
    assert_eq!(planned.statements, from_nothing.statements);
    assert!(planned.statements.iter().any(|sql| sql == SHARED_CONTEXT));
    apply(&database, &planned).await.unwrap();
    // SQLite stores the same definition as for the statement of earlier releases.
    let stored: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE name = '__graphql_orm_retention_context'",
    )
    .fetch_one(database.pool())
    .await
    .unwrap();
    assert_eq!(stored, CONTEXT);
    for name in ["ledger", "receipts", "audits"] {
        assert!(purge_enabled(&database, name).await, "{name}");
        rejects_changes(database.pool(), name).await;
    }

    // It outlives the last table that uses it.
    for name in ["ledger", "receipts", "audits"] {
        run(database.pool(), &format!("DROP TABLE {name}")).await;
    }
    let planned = plan(&database, "v4", &schema([table("invoices", true, true)]))
        .await
        .unwrap();
    apply(&database, &planned).await.unwrap();
    assert!(purge_enabled(&database, "invoices").await);
}

/// Modules that do not know each other's tables, each with its own migration.
#[tokio::test]
async fn modules_planned_apart_share_the_context() {
    let ledger = schema([table("ledger", true, true)]);
    let receipts = schema([table("receipts", true, true)]);
    let empty = schema([]);
    for path in ["models", "manager", "live", "steps"] {
        let (database, _other, _files) = databases().await;
        // Both are planned before either is applied.
        let mut planned = Vec::new();
        for (version, target) in [("ledger-1", &ledger), ("receipts-1", &receipts)] {
            planned.push(match path {
                "live" => plan(&database, version, target).await.unwrap(),
                _ => database
                    .schema()
                    .plan_migration(version, "module", &empty, target)
                    .unwrap(),
            });
        }
        for planned in &planned {
            match path {
                "models" => apply_statements(&database, &planned.version, &planned.statements)
                    .await
                    .unwrap(),
                "steps" => {
                    let target = if planned.version == "ledger-1" {
                        &ledger
                    } else {
                        &receipts
                    };
                    let plan = build_migration_plan(DatabaseBackend::Sqlite, &empty, target);
                    let statements = plan
                        .steps
                        .iter()
                        .flat_map(|step| render_migration_step(DatabaseBackend::Sqlite, step))
                        .collect::<Vec<_>>();
                    apply_statements(&database, &planned.version, &statements)
                        .await
                        .unwrap();
                }
                _ => drop(apply(&database, planned).await.unwrap()),
            }
        }
        for name in ["ledger", "receipts"] {
            assert!(purge_enabled(&database, name).await, "{path} {name}");
            rejects_changes(database.pool(), name).await;
        }
        assert_eq!(history(database.pool()).await.len(), 2, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_start_different_modules_on_one_database_at_once() {
    let (database, _other, files) = databases().await;
    // The history table is not what this test is about.
    database.apply_migrations(&[]).await.unwrap();
    // Slow storage must not run into the default busy timeout.
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&files.0[0])
        .busy_timeout(std::time::Duration::from_secs(120));
    let gate = std::sync::Arc::new(tokio::sync::Barrier::new(6));
    let hosts = (0..6).map(|host| {
        let (options, gate) = (options.clone(), gate.clone());
        tokio::spawn(async move {
            let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
            let database = Database::<SqliteBackend>::new(pool);
            let target = schema([table(&format!("module_{host}"), true, true)]);
            let planned = plan(&database, &format!("module-{host}"), &target)
                .await
                .unwrap();
            gate.wait().await;
            apply(&database, &planned).await.map(|_| ())
        })
    });
    for host in hosts.collect::<Vec<_>>() {
        host.await.unwrap().unwrap();
    }
    for host in 0..6 {
        let name = format!("module_{host}");
        assert!(purge_enabled(&database, &name).await, "{name}");
        rejects_changes(database.pool(), &name).await;
    }
}

/// Apply `stages` in both ways that go through several versions.
async fn apply_stages(database: &Database<SqliteBackend>, stages: &[SchemaStage], upgrade: bool) {
    if upgrade {
        let abi = SchemaAbi::new(stages.to_vec()).unwrap();
        let last = &stages.last().unwrap().version;
        database
            .schema()
            .apply_upgrade(&abi, last, DESTRUCTIVE())
            .await
            .unwrap();
    } else {
        database
            .apply_schema_stages_with_options(stages, DESTRUCTIVE())
            .await
            .unwrap();
        assert!(
            database
                .plan_schema_stages(stages)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(history(database.pool()).await.len(), stages.len());
}

#[tokio::test]
async fn stages_can_drop_and_create_purge_tables() {
    let stages = |middle: SchemaModel, first: TableModel, last: &str| {
        vec![
            SchemaStage::new("v1", "one", schema([first])),
            SchemaStage::new("v2", "drop", middle),
            SchemaStage::new("v3", "create", schema([table(last, true, true)])),
        ]
    };
    let none = || schema([table("plain_rows", false, false)]);
    for upgrade in [false, true] {
        // An earlier stage created the context.
        let (database, _other, _files) = databases().await;
        let pending = stages(none(), table("ledger", true, true), "receipts");
        apply_stages(&database, &pending, upgrade).await;
        assert!(purge_enabled(&database, "receipts").await);

        // A live purge table is dropped and created again.
        let (database, _other, _files) = databases().await;
        let pending = stages(none(), table("ledger", true, true), "ledger");
        database.apply_schema_stages(&pending[..1]).await.unwrap();
        apply_stages(&database, &pending, upgrade).await;
        assert!(purge_enabled(&database, "ledger").await);

        // The context is unused, and a live table comes back with purge.
        let (database, _other, _files) = databases().await;
        run(database.pool(), CONTEXT).await;
        let pending = stages(none(), table("ledger", true, false), "ledger");
        database.apply_schema_stages(&pending[..1]).await.unwrap();
        apply_stages(&database, &pending, upgrade).await;
        assert!(purge_enabled(&database, "ledger").await);
    }
}

/// Everything that has the name but would not protect a purge-enabled table.
fn foreign_contexts() -> Vec<String> {
    let name = "__graphql_orm_retention_context";
    let mut objects = [
        "table_name TEXT PRIMARY KEY NOT NULL, extra TEXT",
        "table_name TEXT PRIMARY KEY NOT NULL CHECK (length(table_name) = 0)",
        "table_name TEXT PRIMARY KEY NOT NULL REFERENCES host_rows(id)",
        "table_name INTEGER PRIMARY KEY NOT NULL",
        "table_name TEXT PRIMARY KEY",
        "table_name TEXT NOT NULL",
        "label TEXT PRIMARY KEY NOT NULL",
    ]
    .map(|columns| format!("CREATE TABLE {name} ({columns})"))
    .to_vec();
    objects.extend([
        format!("CREATE VIEW {name} AS SELECT 'ledger' AS table_name"),
        format!("CREATE INDEX {name} ON host_rows (label)"),
        CONTEXT.replace(name, &name.to_uppercase()),
        format!("{CONTEXT}; INSERT INTO {name} VALUES ('ledger')"),
        format!("{CONTEXT}; CREATE INDEX host_index ON {name} (table_name)"),
        // Would write the marker back after the first purge removed it.
        format!(
            "{CONTEXT}; CREATE TRIGGER host_trigger AFTER DELETE ON {name} BEGIN INSERT INTO {name} VALUES (old.table_name); END"
        ),
        // SQLite records the table name as the statement wrote it.
        format!(
            "{CONTEXT}; CREATE TRIGGER host_trigger AFTER DELETE ON {} BEGIN SELECT 1; END",
            name.to_uppercase()
        ),
    ]);
    objects
}

#[tokio::test]
async fn a_retention_context_that_is_not_the_orms_is_never_adopted() {
    let name = "__graphql_orm_retention_context";
    let target = schema([table("ledger", true, true)]);
    for sql in foreign_contexts() {
        // Before planning.
        let (database, _other, _files) = seeded().await;
        sqlx::raw_sql(&sql).execute(database.pool()).await.unwrap();
        let planned = plan(&database, "v1", &target).await.unwrap();
        refused(&database, &planned, name).await;

        // After planning.
        let (database, other, _files) = seeded().await;
        let planned = plan(&database, "v1", &target).await.unwrap();
        sqlx::raw_sql(&sql).execute(&other).await.unwrap();
        refused(&database, &planned, name).await;

        // The way out: remove the object and apply the same plan.
        let kind = ["VIEW", "INDEX"]
            .into_iter()
            .find(|kind| sql.starts_with(&format!("CREATE {kind} ")))
            .unwrap_or("TABLE");
        run(&other, &format!("DROP {kind} {name}")).await;
        apply(&database, &planned).await.unwrap();
        assert!(purge_enabled(&database, "ledger").await, "{sql}");
    }
}

/// The repairs that `MIGRATION.md` gives for a context that is not the ORM's, on a
/// database that already has a purge table and with default apply options.
#[tokio::test]
async fn the_documented_context_repairs_need_no_destructive_plan() {
    let name = "__graphql_orm_retention_context";
    let recreate = format!("DROP TABLE {name}; {CONTEXT}");
    let trigger = format!("CREATE TRIGGER host_trigger AFTER DELETE ON {name} BEGIN SELECT 1; END");
    let index = format!("CREATE INDEX host_index ON {name} (table_name)");
    let row = format!("INSERT INTO {name} VALUES ('ledger')");
    let column = format!("ALTER TABLE {name} ADD COLUMN extra TEXT");
    let view = format!("DROP TABLE {name}; CREATE VIEW {name} AS SELECT 'x' AS table_name");
    for (change, repair) in [
        (trigger, "DROP TRIGGER host_trigger".to_owned()),
        (index, "DROP INDEX host_index".to_owned()),
        (row, format!("DELETE FROM {name}")),
        (column, recreate),
        (view, format!("DROP VIEW {name}; {CONTEXT}")),
    ] {
        let (database, _other, _files) = seeded().await;
        let ledger = schema([table("ledger", true, true)]);
        let planned = plan(&database, "v1", &ledger).await.unwrap();
        apply(&database, &planned).await.unwrap();
        let both = schema([table("ledger", true, true), table("receipts", true, true)]);

        sqlx::raw_sql(&change)
            .execute(database.pool())
            .await
            .unwrap();
        let planned = plan(&database, "v2", &both).await.unwrap();
        assert!(apply(&database, &planned).await.is_err(), "{change}");

        sqlx::raw_sql(&format!("BEGIN; {repair}; COMMIT"))
            .execute(database.pool())
            .await
            .unwrap();
        let planned = plan(&database, "v2", &both).await.unwrap();
        apply(&database, &planned).await.unwrap();
        assert!(purge_enabled(&database, "ledger").await, "{change}");
        assert!(purge_enabled(&database, "receipts").await, "{change}");
    }
}

#[tokio::test]
async fn an_object_on_the_context_counts_as_a_change_that_maintenance_repairs() {
    let (database, _other, _files) = seeded().await;
    let ledger = schema([table("ledger", true, true)]);
    let planned = plan(&database, "v1", &ledger).await.unwrap();
    apply(&database, &planned).await.unwrap();
    run(
        database.pool(),
        "CREATE TRIGGER host_trigger AFTER DELETE ON __graphql_orm_retention_context BEGIN SELECT 1; END",
    )
    .await;
    assert!(!purge_enabled(&database, "ledger").await);

    // A new purge table in the same plan does not get in the way.
    let both = schema([table("ledger", true, true), table("receipts", true, true)]);
    let planned = plan(&database, "v2", &both).await.unwrap();
    database
        .schema()
        .apply_migration(&planned, DESTRUCTIVE())
        .await
        .unwrap();
    assert!(purge_enabled(&database, "ledger").await);
    assert!(purge_enabled(&database, "receipts").await);
}

/// One connection, so TEMP objects are the ones the migration sees.
async fn single_connection() -> Database<SqliteBackend> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let database = Database::<SqliteBackend>::new(pool);
    let host = schema([table("host_rows", false, false)]);
    let planned = plan(&database, "v0", &host).await.unwrap();
    apply(&database, &planned).await.unwrap();
    run(
        database.pool(),
        "INSERT INTO host_rows VALUES ('1', 'kept')",
    )
    .await;
    database
}

#[tokio::test]
async fn a_temp_object_never_stands_in_for_the_context() {
    let name = "__graphql_orm_retention_context";
    let target = schema([table("ledger", true, true)]);
    let temp = CONTEXT.replace("CREATE TABLE", "CREATE TEMP TABLE");

    let empty = schema([]);
    let planned = single_connection()
        .await
        .schema()
        .plan_migration("v1", "model", &empty, &target)
        .unwrap();

    // A clean TEMP table does not hide a marked or a changed context.
    for change in [
        format!("INSERT INTO main.{name} VALUES ('ledger')"),
        format!("ALTER TABLE main.{name} ADD COLUMN extra TEXT"),
    ] {
        let database = single_connection().await;
        for sql in [CONTEXT, temp.as_str(), change.as_str()] {
            run(database.pool(), sql).await;
        }
        refused(&database, &planned, name).await;
    }

    // A marked TEMP table neither blocks the migration nor lifts the protection.
    let database = single_connection().await;
    for sql in [
        temp.clone(),
        format!("INSERT INTO temp.{name} VALUES ('ledger')"),
    ] {
        run(database.pool(), &sql).await;
    }
    apply(&database, &planned).await.unwrap();
    rejects_changes(database.pool(), "ledger").await;
}

#[tokio::test]
async fn a_temp_table_never_takes_the_triggers_of_the_real_one() {
    // SQLite resolves the name to the TEMP table, for new tables and for
    // maintenance, and creates the triggers there without an error.
    let object = "graphql_orm_append_only_ledger_update";
    let ledger = schema([table("ledger", true, false)]);
    let database = single_connection().await;
    let planned = plan(&database, "v1", &ledger).await.unwrap();
    run(database.pool(), "CREATE TEMP TABLE ledger (id, label)").await;
    refused(&database, &planned, object).await;

    let database = single_connection().await;
    let plain = schema([table("ledger", false, false)]);
    let created = plan(&database, "v1", &plain).await.unwrap();
    apply(&database, &created).await.unwrap();
    let planned = plan(&database, "v2", &ledger).await.unwrap();
    run(database.pool(), "CREATE TEMP TABLE ledger (id, label)").await;
    refused(&database, &planned, object).await;
    // A main trigger of another table must not mask the TEMP shadow.
    let shadowed = single_connection().await;
    let create = plan(&shadowed, "shadow", &ledger).await.unwrap();
    run(shadowed.pool(), "CREATE TEMP TABLE ledger (id, label)").await;
    run(shadowed.pool(),"CREATE TRIGGER graphql_orm_append_only_ledger_update BEFORE UPDATE ON host_rows BEGIN SELECT 1; END").await;
    refused(&shadowed, &create, object).await;

    // Another TEMP table, with triggers of its own, does not matter.
    for sql in [
        "DROP TABLE temp.ledger",
        "CREATE TEMP TABLE other (id)",
        "CREATE TEMP TRIGGER graphql_orm_append_only_other_update BEFORE UPDATE ON other BEGIN SELECT 1; END",
    ] {
        run(database.pool(), sql).await;
    }
    apply(&database, &planned).await.unwrap();
    rejects_changes(database.pool(), "ledger").await;
}

#[test]
fn an_isolated_step_and_a_pure_plan_render_the_same_creates() {
    let empty = schema([]);
    let target = schema([
        table("events", true, false),
        table("ledger", true, true),
        table("receipts", true, true),
    ]);
    let plan = build_migration_plan(DatabaseBackend::Sqlite, &empty, &target);
    let mut steps = Vec::new();
    for step in &plan.steps {
        let statements = render_migration_step(DatabaseBackend::Sqlite, step);
        assert!(statements.iter().all(|sql| sql.starts_with("CREATE ")));
        // Only the shared context may exist already.
        let purge = matches!(step, MigrationStep::CreateTable(table) if table.retention_purge);
        let optional = statements
            .iter()
            .filter(|sql| sql.contains("IF NOT EXISTS"))
            .collect::<Vec<_>>();
        assert_eq!(optional, if purge { vec![SHARED_CONTEXT] } else { vec![] });
        steps.extend(statements);
    }
    assert_eq!(plan.statements, steps);
}

fn runtime_schema(tables: &[(&str, bool)]) -> ValidatedRuntimeSchema {
    let collections = tables
        .iter()
        .map(|(name, purge)| {
            let id = format!("{name}.id");
            let api_name = format!("Runtime{}{}", name[..1].to_uppercase(), &name[1..]);
            serde_json::json!({
                "id": name, "api_type_name": api_name,
                "api_plural_name": format!("{api_name}s"),
                "physical_table": name, "primary_key": [id],
                "append_only": true, "retention_purge": purge,
                "fields": [{
                    "id": id, "api_name": "id", "physical_column": "id",
                    "value_kind": "string", "nullable": false, "unique": false,
                    "filterable": false, "sortable": false, "generated": false,
                    "default": null
                }],
                "relations": [], "indexes": [], "composite_unique": [], "default_order": []
            })
        })
        .collect::<Vec<_>>();
    serde_json::from_value::<RuntimeSchema>(serde_json::json!({ "collections": collections }))
        .unwrap()
        .validate()
        .unwrap()
}

async fn plan_owned(
    database: &Database<SqliteBackend>,
    version: &str,
    tables: &[(&str, bool)],
) -> Result<OwnedPlannedMigration, RuntimeMigrationError> {
    let target = runtime_schema(tables)
        .physical_schema::<SqliteBackend>(RuntimeMigrationLimits::default())
        .unwrap();
    let ownership =
        ManagedTableSet::new(tables.iter().map(|(name, _)| (*name).to_owned())).unwrap();
    database
        .schema()
        .plan_owned_migration(
            version,
            "runtime",
            &target,
            &ownership,
            PlanOptions::managed_tables_only(),
        )
        .await
}

fn ownership_mismatch(error: &RuntimeMigrationError) -> bool {
    matches!(error, RuntimeMigrationError::Diagnostics(found)
        if found.0[0].code == RuntimeMigrationDiagnosticCode::OwnershipMismatch)
}

fn baseline_mismatch(error: &RuntimeMigrationError) -> bool {
    matches!(error, RuntimeMigrationError::Diagnostics(found)
        if found.0[0].code == RuntimeMigrationDiagnosticCode::BaselineMismatch)
}

#[tokio::test]
async fn runtime_collections_only_create_and_fail_on_a_taken_trigger() {
    let (database, other, _files) = seeded().await;
    let planned = plan_owned(&database, "r1", &[("note", false)])
        .await
        .unwrap();
    assert!(
        planned
            .statements()
            .iter()
            .all(|sql| sql.starts_with("CREATE "))
    );
    run(
        &other,
        "CREATE TRIGGER graphql_orm_append_only_note_delete BEFORE DELETE ON host_rows BEGIN SELECT 1; END",
    )
    .await;
    let before = (
        catalog(database.pool()).await,
        history(database.pool()).await,
    );
    let manager = database.schema();
    let error = manager
        .apply_owned_migration(&planned, ApplyOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, RuntimeMigrationError::Database(error)
            if error.to_string().contains("graphql_orm_append_only_note_delete")),
        "{error:?}"
    );
    assert_eq!(
        before,
        (
            catalog(database.pool()).await,
            history(database.pool()).await
        )
    );

    run(&other, "DROP TRIGGER graphql_orm_append_only_note_delete").await;
    manager
        .apply_owned_migration(&planned, ApplyOptions::default())
        .await
        .unwrap();
    let recorded = history(database.pool()).await;
    assert_eq!(recorded[0].0, "r1");
    assert_eq!(recorded[0].1.as_deref(), Some(planned.plan_hash()));
    let again = plan_owned(&database, "r1", &[("note", false)])
        .await
        .unwrap();
    assert!(again.statements().is_empty());
    assert!(
        manager
            .apply_owned_migration(&again, ApplyOptions::default())
            .await
            .unwrap()
            .already_applied
    );
}

#[tokio::test]
async fn runtime_collections_share_the_context_and_refuse_any_other() {
    let (database, _other, _files) = seeded().await;
    let manager = database.schema();
    // The second module owns neither the first table nor the context.
    for (version, tables) in [("r1", [("note", true)]), ("r2", [("memo", true)])] {
        let planned = plan_owned(&database, version, &tables).await.unwrap();
        assert!(planned.statements().iter().any(|sql| sql == SHARED_CONTEXT));
        manager
            .apply_owned_migration(&planned, ApplyOptions::default())
            .await
            .unwrap();
    }
    assert!(purge_enabled(&database, "note").await && purge_enabled(&database, "memo").await);

    // One that is not the ORM's is refused while planning and after it.
    for sql in foreign_contexts() {
        let (database, _other, _files) = seeded().await;
        sqlx::raw_sql(&sql).execute(database.pool()).await.unwrap();
        let error = plan_owned(&database, "r1", &[("note", true)])
            .await
            .err()
            .unwrap();
        assert!(ownership_mismatch(&error), "{sql}: {error:?}");

        let (database, other, _files) = seeded().await;
        let planned = plan_owned(&database, "r1", &[("note", true)])
            .await
            .unwrap();
        sqlx::raw_sql(&sql).execute(&other).await.unwrap();
        let before = catalog(database.pool()).await;
        let error = database
            .schema()
            .apply_owned_migration(&planned, ApplyOptions::default())
            .await
            .unwrap_err();
        // An index on a host table, and a table that only looks like the context,
        // are part of the live schema that the plan was made for.
        let in_baseline = sql.starts_with("CREATE INDEX ") || sql.contains("__GRAPHQL_ORM");
        assert!(
            ownership_mismatch(&error) || in_baseline && baseline_mismatch(&error),
            "{sql}: {error:?}"
        );
        assert_eq!(before, catalog(database.pool()).await);
    }
}

#[tokio::test]
async fn existing_tables_never_take_another_tables_trigger() {
    for (before, purge, event) in [(true, false, "update"), (false, true, "delete")] {
        let (db, other, _files) = seeded().await;
        let plain = plan(&db, "plain", &schema([table("events", false, false)]))
            .await
            .unwrap();
        apply(&db, &plain).await.unwrap();
        run(&other, "INSERT INTO events VALUES ('old','retained')").await;
        let name = format!("graphql_orm_append_only_events_{event}");
        let collision = format!(
            "CREATE TRIGGER {} BEFORE DELETE ON host_rows BEGIN SELECT 1; END",
            name.to_uppercase()
        );
        if before {
            run(&other, &collision).await;
        }
        let enabled = plan(&db, "protect", &schema([table("events", true, purge)]))
            .await
            .unwrap();
        if !before {
            run(&other, &collision).await;
        }
        refused(&db, &enabled, &name).await;
        run(&other, &format!("DROP TRIGGER {name}")).await;
        apply(&db, &enabled).await.unwrap();
        rejects_changes(&other, "events").await;
        let kept: String = sqlx::query_scalar("SELECT label FROM events WHERE id='old'")
            .fetch_one(&other)
            .await
            .unwrap();
        assert_eq!(kept, "retained");
    }
}

#[tokio::test]
async fn unrelated_temp_trigger_does_not_prevent_enforcement() {
    for existing in [false, true] {
        let db = single_connection().await;
        if existing {
            let plain = plan(&db, "plain", &schema([table("ledger", false, false)]))
                .await
                .unwrap();
            apply(&db, &plain).await.unwrap();
        }
        let target = schema([table("ledger", true, false)]);
        let enabled = plan(&db, "protect", &target).await.unwrap();
        run(db.pool(), "CREATE TEMP TABLE other (id)").await;
        run(db.pool(),"CREATE TEMP TRIGGER graphql_orm_append_only_ledger_update BEFORE UPDATE ON other BEGIN SELECT 1; END").await;
        apply(&db, &enabled).await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM temp.sqlite_master WHERE type='trigger' AND tbl_name='other'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 1);
        rejects_changes(db.pool(), "ledger").await;
    }
}

#[tokio::test]
async fn disabling_protection_checks_the_exact_table_and_rolls_back_both_drops() {
    let db = single_connection().await;
    let name = "note'é";
    let protected = plan(&db, "protected", &schema([table(name, true, false)]))
        .await
        .unwrap();
    apply(&db, &protected).await.unwrap();
    let disable = plan(&db, "disable", &schema([table(name, false, false)]))
        .await
        .unwrap();
    // A different table can have the same sanitized base. The first drop
    // must roll back when the second name has moved since planning.
    run(db.pool(), "CREATE TABLE \"note'ü\" (id TEXT)").await;
    run(
        db.pool(),
        "DROP TRIGGER graphql_orm_append_only_note___delete",
    )
    .await;
    run(db.pool(),"CREATE TRIGGER graphql_orm_append_only_note___delete BEFORE DELETE ON \"note'ü\" BEGIN SELECT 1; END").await;
    unchanged_after(&db, "graphql_orm_append_only_note___delete", async || {
        db.schema()
            .apply_migration(&disable, DESTRUCTIVE())
            .await
            .map(|_| ())
    })
    .await;
    run(
        db.pool(),
        "DROP TRIGGER graphql_orm_append_only_note___delete",
    )
    .await;
    db.schema()
        .apply_migration(&disable, DESTRUCTIVE())
        .await
        .unwrap();
}

#[tokio::test]
async fn additive_enforcement_never_replaces_the_shared_context() {
    let (db, other, _files) = seeded().await;
    let plain = plan(&db, "plain", &schema([table("events", false, false)]))
        .await
        .unwrap();
    apply(&db, &plain).await.unwrap();
    let enabled = plan(&db, "enable", &schema([table("events", true, true)]))
        .await
        .unwrap();
    assert!(enabled.statements.iter().any(|sql| sql == SHARED_CONTEXT));
    run(&other, "CREATE TABLE __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL CHECK (0))").await;
    refused(&db, &enabled, "__graphql_orm_retention_context").await;
}
