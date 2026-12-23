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

/// Applying `plan` fails, names `object` and changes nothing.
async fn refused(database: &Database<SqliteBackend>, plan: &PlannedMigration, object: &str) {
    let before = (
        catalog(database.pool()).await,
        history(database.pool()).await,
    );
    let error = apply(database, plan).await.unwrap_err().to_string();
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
}

#[tokio::test]
async fn maintenance_of_an_existing_table_keeps_its_statements() {
    let update = EVENTS[2];
    let delete = EVENTS[3];
    let drops = [
        "DROP TRIGGER IF EXISTS graphql_orm_append_only_events_update",
        "DROP TRIGGER IF EXISTS graphql_orm_append_only_events_delete",
    ];
    let purge_delete = "CREATE TRIGGER graphql_orm_append_only_events_delete BEFORE DELETE ON events WHEN NOT EXISTS (SELECT 1 FROM __graphql_orm_retention_context WHERE table_name = 'events') BEGIN SELECT RAISE(ABORT, 'append-only entity'); END";
    let drop_context = "DROP TABLE IF EXISTS __graphql_orm_retention_context";
    let (database, _other, _files) = seeded().await;
    let created = plan(&database, "v1", &schema([table("events", false, false)]))
        .await
        .unwrap();
    apply(&database, &created).await.unwrap();
    for (version, append_only, purge, expected) in [
        ("v2", true, false, vec![drops[0], drops[1], update, delete]),
        (
            "v3",
            true,
            true,
            vec![
                drop_context,
                CONTEXT,
                drops[0],
                drops[1],
                update,
                purge_delete,
            ],
        ),
        ("v4", false, false, vec![drops[0], drops[1]]),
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
    // Two new tables in one plan create it once, before the first trigger.
    let target = schema([table("ledger", true, true), table("receipts", true, true)]);
    let planned = plan(&database, "v1", &target).await.unwrap();
    assert!(
        planned
            .statements
            .iter()
            .all(|sql| sql.starts_with("CREATE "))
    );
    assert_eq!(
        planned.statements.iter().position(|sql| sql == CONTEXT),
        Some(1)
    );
    assert_eq!(
        planned
            .statements
            .iter()
            .filter(|sql| *sql == CONTEXT)
            .count(),
        1
    );
    apply(&database, &planned).await.unwrap();

    // A later table uses the one that is there, also when the planner leaves
    // the tables that use it out as unmanaged.
    let planned = plan(&database, "v2", &schema([table("audits", true, true)]))
        .await
        .unwrap();
    assert!(
        planned
            .statements
            .iter()
            .all(|sql| sql.starts_with("CREATE "))
    );
    assert!(!planned.statements.iter().any(|sql| sql == CONTEXT));
    apply(&database, &planned).await.unwrap();
    for name in ["ledger", "receipts", "audits"] {
        assert!(purge_enabled(&database, name).await, "{name}");
        rejects_changes(database.pool(), name).await;
    }

    // Planning from models finds it through the source schema, managed or not.
    let live = introspect_sqlite_schema(&database).await.unwrap();
    let from_models = database
        .schema()
        .plan_migration_with_options(
            "v3",
            "models",
            &live,
            &schema([table("invoices", true, true)]),
            PlanOptions::managed_tables_only(),
        )
        .unwrap();
    assert!(!from_models.statements.iter().any(|sql| sql == CONTEXT));

    // It outlives the last table that uses it.
    for name in ["ledger", "receipts", "audits"] {
        run(database.pool(), &format!("DROP TABLE {name}")).await;
    }
    let planned = plan(&database, "v4", &schema([table("invoices", true, true)]))
        .await
        .unwrap();
    assert!(!planned.statements.iter().any(|sql| sql == CONTEXT));
    apply(&database, &planned).await.unwrap();
    assert!(purge_enabled(&database, "invoices").await);
}

#[tokio::test]
async fn later_stages_know_the_context_an_earlier_stage_created() {
    let stages = vec![
        SchemaStage::new("v1", "one", schema([table("ledger", true, true)])),
        SchemaStage::new("v2", "none", schema([table("plain_rows", false, false)])),
        SchemaStage::new("v3", "two", schema([table("receipts", true, true)])),
    ];
    for upgrade in [false, true] {
        let (database, _other, _files) = databases().await;
        if upgrade {
            let abi = SchemaAbi::new(stages.clone()).unwrap();
            database
                .schema()
                .apply_upgrade(&abi, "v3", DESTRUCTIVE())
                .await
                .unwrap();
        } else {
            database
                .apply_schema_stages_with_options(&stages, DESTRUCTIVE())
                .await
                .unwrap();
            assert!(
                database
                    .plan_schema_stages(&stages)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(purge_enabled(&database, "receipts").await);
        assert_eq!(history(database.pool()).await.len(), 3);
    }
}

#[tokio::test]
async fn later_stages_know_the_context_a_live_purge_table_uses() {
    let stages = vec![
        SchemaStage::new("v1", "one", schema([table("ledger", true, true)])),
        SchemaStage::new("v2", "none", schema([table("plain_rows", false, false)])),
        SchemaStage::new("v3", "again", schema([table("ledger", true, true)])),
    ];
    for upgrade in [false, true] {
        let (database, _other, _files) = databases().await;
        database.apply_schema_stages(&stages[..1]).await.unwrap();
        // The live table is dropped first, so only the context outlives it.
        if upgrade {
            let abi = SchemaAbi::new(stages.clone()).unwrap();
            database
                .schema()
                .apply_upgrade(&abi, "v3", DESTRUCTIVE())
                .await
                .unwrap();
        } else {
            database
                .apply_schema_stages_with_options(&stages, DESTRUCTIVE())
                .await
                .unwrap();
        }
        assert!(purge_enabled(&database, "ledger").await);
        assert_eq!(history(database.pool()).await.len(), 3);
    }
}

#[tokio::test]
async fn a_retention_context_that_is_not_the_orms_is_never_adopted() {
    let name = "__graphql_orm_retention_context";
    let target = schema([table("ledger", true, true)]);
    for sql in [
        format!("CREATE TABLE {name} (table_name TEXT PRIMARY KEY NOT NULL, extra TEXT)"),
        format!("CREATE TABLE {name} (table_name TEXT PRIMARY KEY)"),
        format!("CREATE VIEW {name} AS SELECT 'ledger' AS table_name"),
        format!("CREATE INDEX {name} ON host_rows (label)"),
        CONTEXT.replace(name, &name.to_uppercase()),
        format!("{CONTEXT}; INSERT INTO {name} VALUES ('ledger')"),
    ] {
        // Before planning.
        let (database, _other, _files) = seeded().await;
        sqlx::raw_sql(&sql).execute(database.pool()).await.unwrap();
        let planned = plan(&database, "v1", &target).await.unwrap();
        assert!(planned.statements.iter().any(|sql| sql == CONTEXT));
        refused(&database, &planned, name).await;

        // After planning.
        let (database, other, _files) = seeded().await;
        let planned = plan(&database, "v1", &target).await.unwrap();
        sqlx::raw_sql(&sql).execute(&other).await.unwrap();
        refused(&database, &planned, name).await;
    }
}

#[tokio::test]
async fn a_retention_context_that_changes_after_planning_fails_the_migration() {
    let name = "__graphql_orm_retention_context";
    for sql in [
        format!("DROP TABLE {name}"),
        format!("ALTER TABLE {name} ADD COLUMN extra TEXT"),
        format!("INSERT INTO {name} VALUES ('ledger')"),
    ] {
        let (database, other, _files) = seeded().await;
        run(database.pool(), CONTEXT).await;
        let planned = plan(&database, "v1", &schema([table("ledger", true, true)]))
            .await
            .unwrap();
        assert!(!planned.statements.iter().any(|sql| sql == CONTEXT));
        run(&other, &sql).await;
        refused(&database, &planned, name).await;
    }
}

#[tokio::test]
async fn a_new_purge_table_does_not_block_the_repair_of_a_changed_context() {
    let (database, _other, _files) = seeded().await;
    let first = plan(&database, "v1", &schema([table("ledger", true, true)]))
        .await
        .unwrap();
    apply(&database, &first).await.unwrap();
    run(
        database.pool(),
        "ALTER TABLE __graphql_orm_retention_context ADD COLUMN extra TEXT",
    )
    .await;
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

#[test]
fn an_isolated_step_and_a_pure_plan_only_create() {
    let empty = schema([]);
    let target = schema([table("events", true, false), table("ledger", true, true)]);
    let plan = build_migration_plan(DatabaseBackend::Sqlite, &empty, &target);
    assert!(plan.statements.iter().all(|sql| sql.starts_with("CREATE ")));
    for step in &plan.steps {
        let statements = render_migration_step(DatabaseBackend::Sqlite, step);
        assert!(statements.iter().all(|sql| sql.starts_with("CREATE ")));
        assert!(!statements.iter().any(|sql| sql.contains("IF NOT EXISTS")));
        // Alone, a purge-enabled step brings the context its trigger reads.
        assert_eq!(
            statements.iter().any(|sql| sql == CONTEXT),
            matches!(step, MigrationStep::CreateTable(table) if table.retention_purge)
        );
    }

    // A purge table in the source schema already has it.
    let source = schema([table("receipts", true, true)]);
    let both = schema([table("ledger", true, true), table("receipts", true, true)]);
    let plan = build_migration_plan(DatabaseBackend::Sqlite, &source, &both);
    assert_eq!(plan.steps.len(), 1);
    assert!(!plan.statements.iter().any(|sql| sql == CONTEXT));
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
async fn runtime_collections_share_a_usable_context_and_refuse_any_other() {
    let (database, other, _files) = seeded().await;
    let manager = database.schema();
    let first = plan_owned(&database, "r1", &[("note", true)])
        .await
        .unwrap();
    assert!(first.statements().iter().any(|sql| sql == CONTEXT));
    // It appears between planning and apply.
    run(&other, CONTEXT).await;
    let error = manager
        .apply_owned_migration(&first, ApplyOptions::default())
        .await
        .unwrap_err();
    assert!(ownership_mismatch(&error), "{error:?}");

    // A new plan uses it, and so does a later collection.
    for (version, tables) in [
        ("r1", vec![("note", true)]),
        ("r2", vec![("note", true), ("memo", true)]),
    ] {
        let planned = plan_owned(&database, version, &tables).await.unwrap();
        assert!(!planned.statements().iter().any(|sql| sql == CONTEXT));
        manager
            .apply_owned_migration(&planned, ApplyOptions::default())
            .await
            .unwrap();
    }
    assert!(purge_enabled(&database, "note").await && purge_enabled(&database, "memo").await);

    // One that is not the ORM's is refused while planning.
    let (database, _other, _files) = seeded().await;
    run(
        database.pool(),
        "CREATE TABLE __graphql_orm_retention_context (table_name TEXT)",
    )
    .await;
    let error = plan_owned(&database, "r1", &[("note", true)])
        .await
        .err()
        .unwrap();
    assert!(ownership_mismatch(&error), "{error:?}");
}
