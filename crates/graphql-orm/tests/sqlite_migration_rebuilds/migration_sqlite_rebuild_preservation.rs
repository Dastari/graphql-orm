#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
use graphql_orm::{graphql::orm::*, prelude::*};

async fn setup(sql: &[&str]) -> graphql_orm::Result<Database<SqliteBackend>> {
    let db = Database::<SqliteBackend>::connect_sqlite_with_options(
        "sqlite::memory:",
        graphql_orm::db::ConnectionOptions::default().max_connections(1),
    )
    .await?;
    for sql in sql {
        sqlx::query(sql).execute(db.pool()).await?;
    }
    Ok(db)
}
async fn remove(db: &Database<SqliteBackend>, mode: u8) -> graphql_orm::Result<SchemaModel> {
    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    let table = target
        .tables
        .iter_mut()
        .find(|t| t.table_name == "probe")
        .unwrap();
    match mode {
        0 => {
            table
                .columns
                .iter_mut()
                .find(|c| c.name == "a")
                .unwrap()
                .nullable = true
        }
        1 => table.check_constraints.push(CheckConstraintModel {
            name: "host_check".into(),
            expression: "a IS NOT NULL".into(),
        }),
        _ => table.foreign_keys.push(ForeignKeyModel::single(
            "a",
            "owner",
            "id",
            false,
            DeletePolicy::Restrict,
        )),
    }
    let plan = db
        .schema()
        .plan_migration("remove", "composite only", &current, &target)?;
    assert!(!plan.steps.is_empty());
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    clean(db, &target).await?;
    Ok(target)
}
async fn clean(db: &Database<SqliteBackend>, target: &SchemaModel) -> graphql_orm::Result<()> {
    let actual = introspect_sqlite_schema(db.pool()).await?;
    assert!(
        diff_schema_models_for_backend(DatabaseBackend::Sqlite, &actual, target)
            .steps
            .is_empty()
    );
    assert!(!db.schema().validate(&actual, target)?.has_errors());
    let plan = db
        .schema()
        .plan_migration("replan", "unchanged", &actual, target)?;
    assert!(plan.steps.is_empty(), "{plan:?}");
    Ok(())
}
#[tokio::test]
async fn populated_column_rebuild_preserves_physical_contract() -> graphql_orm::Result<()> {
    for mode in 0..3 {
        for (ddl, insert) in [
            (
                "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT,g TEXT GENERATED ALWAYS AS (a || b) STORED)",
                "INSERT INTO probe(rowid,id,a,b) VALUES (99,'one','name','value')",
            ),
            (
                "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT COLLATE NOCASE UNIQUE)",
                "INSERT INTO probe(rowid,id,a,b) VALUES (99,'one','name','value')",
            ),
            (
                "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT,a TEXT NOT NULL,b TEXT)",
                "INSERT INTO probe VALUES (99,'name','value'),(999,'deleted','value')",
            ),
            (
                "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT REFERENCES parent(id) ON UPDATE CASCADE ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED)",
                "INSERT INTO probe(rowid,id,a,b) VALUES (99,'one','name','value')",
            ),
        ] {
            let db = setup(&[
                "CREATE TABLE owner(id TEXT PRIMARY KEY NOT NULL)",
                "INSERT INTO owner VALUES ('name'),('next'),('updated')",
                "CREATE TABLE parent(id TEXT PRIMARY KEY NOT NULL)",
                "INSERT INTO parent VALUES ('value')",
                ddl,
                insert,
            ])
            .await?;
            sqlx::query("DELETE FROM probe WHERE id=999")
                .execute(db.pool())
                .await?;
            let id_type = if ddl.contains("AUTOINCREMENT") {
                "INTEGER"
            } else {
                "TEXT"
            };
            sqlx::query(&format!("CREATE TABLE child(id TEXT PRIMARY KEY NOT NULL,p {id_type} REFERENCES probe(id) ON UPDATE CASCADE ON DELETE CASCADE)")).execute(db.pool()).await?;
            sqlx::query("INSERT INTO child SELECT 'child',id FROM probe")
                .execute(db.pool())
                .await?;
            sqlx::query("CREATE INDEX host_idx ON probe(a)")
                .execute(db.pool())
                .await?;
            sqlx::query("CREATE TABLE audit(v TEXT)")
                .execute(db.pool())
                .await?;
            sqlx::query("CREATE TRIGGER host_trigger AFTER UPDATE ON probe BEGIN INSERT INTO audit VALUES (new.a); END").execute(db.pool()).await?;
            let target = remove(&db, mode).await?;
            let row: (i64, String) = sqlx::query_as("SELECT rowid,a FROM probe")
                .fetch_one(db.pool())
                .await?;
            assert_eq!(row, (99, "name".into()));
            let children: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM child JOIN probe ON child.p=probe.id")
                    .fetch_one(db.pool())
                    .await?;
            assert_eq!(children, 1);
            let live: String =
                sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name='probe'")
                    .fetch_one(db.pool())
                    .await?;
            if ddl.contains("GENERATED") {
                assert!(live.contains("GENERATED ALWAYS AS (a || b) STORED"));
                let g: String = sqlx::query_scalar("SELECT g FROM probe")
                    .fetch_one(db.pool())
                    .await?;
                assert_eq!(g, "namevalue");
            }
            if ddl.contains("NOCASE") {
                assert!(
                    sqlx::query("INSERT INTO probe(id,a,b) VALUES ('two','name','VALUE')")
                        .execute(db.pool())
                        .await
                        .is_err()
                );
            }
            if ddl.contains("AUTOINCREMENT") {
                let seq: i64 =
                    sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name='probe'")
                        .fetch_one(db.pool())
                        .await?;
                assert_eq!(seq, 999);
                sqlx::query("INSERT INTO probe(a,b) VALUES ('next','value')")
                    .execute(db.pool())
                    .await?;
                let id: i64 = sqlx::query_scalar("SELECT MAX(id) FROM probe")
                    .fetch_one(db.pool())
                    .await?;
                assert_eq!(id, 1000);
            }
            if ddl.contains("CASCADE") {
                assert!(live.contains("ON UPDATE CASCADE"));
                sqlx::query("UPDATE parent SET id='changed'")
                    .execute(db.pool())
                    .await?;
                let b: String = sqlx::query_scalar("SELECT b FROM probe")
                    .fetch_one(db.pool())
                    .await?;
                assert_eq!(b, "changed");
            }
            sqlx::query("UPDATE probe SET a='updated'")
                .execute(db.pool())
                .await?;
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit")
                .fetch_one(db.pool())
                .await?;
            assert!(count > 0);
            clean(&db, &target).await?;
        }
    }
    Ok(())
}
#[tokio::test]
async fn unsupported_shapes_refuse_without_touching_schema_or_rows() -> graphql_orm::Result<()> {
    for ddl in [
        "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT NOT NULL,UNIQUE(a,b)) WITHOUT ROWID",
        "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,rowid TEXT,_rowid_ TEXT,oid TEXT,a TEXT NOT NULL,b TEXT NOT NULL,UNIQUE(a,b))",
    ] {
        let db = setup(&[ddl]).await?;
        sqlx::query("INSERT INTO probe(id,a,b) VALUES ('one','a','b')")
            .execute(db.pool())
            .await?;
        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        target.tables[0]
            .columns
            .iter_mut()
            .find(|c| c.name == "a")
            .unwrap()
            .nullable = true;
        let plan = db
            .schema()
            .plan_migration("refuse", "unsafe", &current, &target)?;
        let before: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        let error = db
            .schema()
            .apply_migration(
                &plan,
                ApplyOptions {
                    record_history: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("UnsupportedCapability"),
            "{error}"
        );
        assert!(!error.to_string().contains("probe"));
        // Refusal precedes even migration-history preparation.
        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        assert_eq!(after, before);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM probe WHERE id='one'")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(count, 1);
    }
    Ok(())
}

#[tokio::test]
async fn virtual_and_shadow_tables_refuse_before_mutation() -> graphql_orm::Result<()> {
    for table in ["probe", "probe_data"] {
        let db = setup(&[
            "CREATE VIRTUAL TABLE probe USING fts5(id,a,b)",
            "INSERT INTO probe VALUES ('one','a','b')",
        ])
        .await?;
        // Model-only planning cannot identify a virtual/shadow source. Apply
        // must inspect the actual table type before executing any rebuild SQL.
        let regular = setup(&[
            "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT NOT NULL)",
        ])
        .await?;
        let mut current = introspect_sqlite_schema(regular.pool()).await?;
        current.tables[0].table_name = table.into();
        current.tables[0].composite_unique_indexes.clear();
        let mut target = current.clone();
        target.tables[0]
            .columns
            .iter_mut()
            .find(|c| c.name == "a")
            .unwrap()
            .nullable = true;
        let plan = db
            .schema()
            .plan_migration("refuse", "virtual", &current, &target)?;
        let before: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        let error = db
            .schema()
            .apply_migration(
                &plan,
                ApplyOptions {
                    record_history: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UnsupportedCapability"));
        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        assert_eq!(before, after);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM probe WHERE id='one'")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(count, 1);
    }
    Ok(())
}
#[tokio::test]
async fn case_variant_temp_rebuild_names_cannot_shadow_main_data() -> graphql_orm::Result<()> {
    for temporary in ["__GRAPHQL_ORM_PROBE_NEW", "probe", "PrObE"] {
        let ddl = format!(
            "CREATE TEMP TABLE {temporary}(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT NOT NULL)"
        );
        let db=setup(&["CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT NOT NULL,UNIQUE(a,b))", "INSERT INTO probe(rowid,id,a,b) VALUES (99,'one','a','b')", &ddl]).await?;
        let current = introspect_sqlite_schema(db.pool()).await?;
        assert_eq!(
            current.tables[0].composite_unique_indexes,
            vec![vec!["a", "b"]],
            "introspection must read main, not TEMP"
        );
        let mut target = current.clone();
        target.tables[0]
            .columns
            .iter_mut()
            .find(|c| c.name == "a")
            .unwrap()
            .nullable = true;
        let plan = db
            .schema()
            .plan_migration("refuse", "temp case shadow", &current, &target)?;
        let before: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM main.sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        let error = db
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UnsupportedCapability"));
        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM main.sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        assert_eq!(before, after);
        let value: (i64, String) = sqlx::query_as("SELECT rowid,id FROM main.probe")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(value, (99, "one".into()));
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM temp.{temporary}"))
            .fetch_one(db.pool())
            .await?;
        assert_eq!(count, 0);
    }
    Ok(())
}

#[tokio::test]
async fn diagnostic_preparation_preserves_host_tables_and_live_rebuild_refuses_collision()
-> graphql_orm::Result<()> {
    for reserved in ["__graphql_orm_probe_new", "__GRAPHQL_ORM_PROBE_NEW"] {
        let db = setup(&[
            "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT NOT NULL,UNIQUE(a,b))",
            "INSERT INTO probe VALUES ('one','a','b')",
            "CREATE TABLE abgraphqlXorm_probe_new(host_data TEXT)",
            "INSERT INTO abgraphqlXorm_probe_new VALUES ('lookalike')",
        ]).await?;
        sqlx::query(&format!("CREATE TABLE {reserved}(host_data TEXT)"))
            .execute(db.pool())
            .await?;
        sqlx::query(&format!(
            "INSERT INTO {reserved} VALUES ('unproven host data')"
        ))
        .execute(db.pool())
        .await?;
        // #417 preparation diagnoses literal candidates and never deletes them.
        db.apply_migrations(&[]).await?;
        let error = remove(&db, 0).await.unwrap_err();
        assert!(
            error.to_string().contains("UnsupportedCapability"),
            "{error}"
        );
        let host: String = sqlx::query_scalar(&format!("SELECT host_data FROM {reserved}"))
            .fetch_one(db.pool())
            .await?;
        assert_eq!(host, "unproven host data");
        let lookalike: String = sqlx::query_scalar("SELECT host_data FROM abgraphqlXorm_probe_new")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(lookalike, "lookalike");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM probe WHERE id='one'")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(count, 1);
    }
    Ok(())
}
#[tokio::test]
async fn migration_restores_an_initially_disabled_fk_pragma() -> graphql_orm::Result<()> {
    let db=setup(&["CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL,b TEXT NOT NULL,UNIQUE(a,b))","INSERT INTO probe VALUES ('one','a','b')", "PRAGMA foreign_keys=OFF"]).await?;
    let target = remove(&db, 0).await?;
    let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(enabled, 0);
    clean(&db, &target).await
}

#[tokio::test]
async fn dropping_a_declared_rowid_alias_preserves_the_physical_rowid() -> graphql_orm::Result<()> {
    let db = setup(&[
        "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,rowid TEXT,a TEXT NOT NULL)",
        "INSERT INTO probe(_rowid_,id,rowid,a) VALUES (99,'one','7','kept')",
    ])
    .await?;
    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    target.tables[0].columns.retain(|c| c.name != "rowid");
    let plan = db
        .schema()
        .plan_migration("drop-alias", "preserve identity", &current, &target)?;
    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;
    let rowid: i64 = sqlx::query_scalar("SELECT rowid FROM probe")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(rowid, 99);
    clean(&db, &target).await
}

#[tokio::test]
async fn storage_class_changes_abort_without_replacing_the_original() -> graphql_orm::Result<()> {
    for enabled in [0, 1] {
        let db = setup(&[
            "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL,a TEXT NOT NULL)",
            "INSERT INTO probe(rowid,id,a) VALUES (99,'one','001')",
        ])
        .await?;
        sqlx::query(&format!("PRAGMA foreign_keys={enabled}"))
            .execute(db.pool())
            .await?;
        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        target.tables[0]
            .columns
            .iter_mut()
            .find(|c| c.name == "a")
            .unwrap()
            .sql_type = "INTEGER".into();
        let plan =
            db.schema()
                .plan_migration("conversion", "refuse changed values", &current, &target)?;
        let error = db
            .schema()
            .apply_migration(
                &plan,
                ApplyOptions {
                    allow_destructive: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UnsupportedCapability"));
        assert!(!error.to_string().contains("001"));
        let row: (i64, String, String) = sqlx::query_as("SELECT rowid,a,typeof(a) FROM probe")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(row, (99, "001".into(), "text".into()));
        let state: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(state, enabled);
        let leftovers: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='__graphql_orm_probe_new'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(leftovers, 0);
        clean(&db, &current).await?;
        remove(&db, 0).await?;
    }
    Ok(())
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "graphql_orm_ai_provider_webhook_receipts",
    plural = "LegacyGraphqlOrmAiProviderWebhookReceipts",
    default_sort = "received_at DESC"
)]
struct LegacyWebhookReceiptRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    provider_kind: String,
    #[filterable(type = "string")]
    provider_event_id: String,
    provider_response_id: Option<String>,
    run_id: Option<graphql_orm::uuid::Uuid>,
    attempt_id: Option<graphql_orm::uuid::Uuid>,
    signature_verified: bool,
    state: String,
    safe_error_code: Option<String>,
    #[sortable]
    received_at: i64,
    processed_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    row_version: i64,
}

#[tokio::test]
async fn legacy_webhook_primary_key_upgrade_requires_live_empty_evidence() -> graphql_orm::Result<()>
{
    for populated in [false, true] {
        let db = setup(&[]).await?;
        let legacy = SchemaModel::from_entities(&[LegacyWebhookReceiptRecord::metadata()]);
        let create = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: vec![],
                tables: vec![],
            },
            &legacy,
        );
        for sql in create.statements {
            sqlx::query(&sql).execute(db.pool()).await?;
        }
        let ddl: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE name='graphql_orm_ai_provider_webhook_receipts'",
        )
        .fetch_one(db.pool())
        .await?;
        assert!(ddl.contains("id TEXT NOT NULL PRIMARY KEY"), "{ddl}");
        if populated {
            sqlx::query("INSERT INTO graphql_orm_ai_provider_webhook_receipts(rowid,id,provider_kind,provider_event_id,signature_verified,state,received_at) VALUES (99,'one','openai','event',1,'received',0)").execute(db.pool()).await?;
        }
        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        let table = &mut target.tables[0];
        table.primary_keys = vec!["id".into(), "provider_kind".into()];
        table
            .columns
            .iter_mut()
            .find(|c| c.name == "provider_kind")
            .unwrap()
            .is_primary_key = true;
        for (name, template) in [
            ("receipt_key", "provider_event_id"),
            ("provider_profile_id", "provider_event_id"),
            ("provider_event_kind", "provider_event_id"),
            ("provider_created_at", "received_at"),
        ] {
            let mut column = table
                .columns
                .iter()
                .find(|c| c.name == template)
                .unwrap()
                .clone();
            column.name = name.into();
            table.columns.push(column);
        }
        table.indexes.push(IndexDef {
            name: "receipt_lookup",
            columns: &[
                "provider_kind",
                "provider_profile_id",
                "provider_response_id",
                "state",
            ],
            column_directions: &[],
            is_unique: false,
            method: IndexMethod::Default,
            is_spatial: false,
            predicate: None,
        });
        let plan = db.schema().plan_migration(
            "upgrade-placeholder",
            "composite receipt identity",
            &current,
            &target,
        )?;
        let before: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        let result = db
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await;
        if populated {
            let error = result.unwrap_err();
            assert!(error.to_string().contains("UnsupportedCapability"));
            let after: Vec<(String, String)> = sqlx::query_as(
                "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
            )
            .fetch_all(db.pool())
            .await?;
            assert_eq!(before, after);
            let row: (i64, String) =
                sqlx::query_as("SELECT rowid,id FROM graphql_orm_ai_provider_webhook_receipts")
                    .fetch_one(db.pool())
                    .await?;
            assert_eq!(row, (99, "one".into()));
            clean(&db, &current).await?;
        } else {
            result?;
            clean(&db, &target).await?;
            for (rowid, kind) in [(99, "openai"), (101, "other")] {
                sqlx::query("INSERT INTO graphql_orm_ai_provider_webhook_receipts(rowid,id,provider_kind,provider_event_id,signature_verified,state,received_at,receipt_key,provider_profile_id,provider_event_kind,provider_created_at) VALUES (?,'one',?,'event',1,'received',0,'receipt','profile','completed',0)").bind(rowid).bind(kind).execute(db.pool()).await?;
            }
            assert!(sqlx::query("UPDATE graphql_orm_ai_provider_webhook_receipts SET provider_kind='openai' WHERE rowid=101").execute(db.pool()).await.is_err());
            clean(&db, &target).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn empty_primary_changes_still_refuse_incoming_fks_and_sequence_history()
-> graphql_orm::Result<()> {
    for ddl in [
        "CREATE TABLE probe(id TEXT NOT NULL PRIMARY KEY,a TEXT NOT NULL)",
        "CREATE TABLE probe(id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,a TEXT NOT NULL)",
        "CREATE TABLE probe(id TEXT COLLATE NOCASE NOT NULL PRIMARY KEY,a TEXT NOT NULL)",
    ] {
        let db = setup(&[ddl]).await?;
        if ddl.contains("AUTOINCREMENT") {
            sqlx::query("INSERT INTO probe VALUES (999,'kept')")
                .execute(db.pool())
                .await?;
            sqlx::query("DELETE FROM probe").execute(db.pool()).await?;
        } else if !ddl.contains("COLLATE") {
            sqlx::query("CREATE TABLE child(p TEXT REFERENCES probe(id))")
                .execute(db.pool())
                .await?;
        }
        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        let table = target
            .tables
            .iter_mut()
            .find(|t| t.table_name == "probe")
            .unwrap();
        table.primary_keys = vec!["id".into(), "a".into()];
        table
            .columns
            .iter_mut()
            .find(|c| c.name == "a")
            .unwrap()
            .is_primary_key = true;
        let plan = db.schema().plan_migration(
            "refuse-primary",
            "keep physical contract",
            &current,
            &target,
        )?;
        let before: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        assert!(
            db.schema()
                .apply_migration(&plan, ApplyOptions::default())
                .await
                .unwrap_err()
                .to_string()
                .contains("UnsupportedCapability")
        );
        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(db.pool())
        .await?;
        assert_eq!(before, after);
        if ddl.contains("AUTOINCREMENT") {
            let seq: i64 = sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name='probe'")
                .fetch_one(db.pool())
                .await?;
            assert_eq!(seq, 999);
        }
        clean(&db, &current).await?;
    }
    Ok(())
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "events", schema_policy = "managed")]
struct LegacyEventRecord {
    #[primary_key]
    #[sortable]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[graphql_orm(one_of = ["A", "B", "C"])]
    kind: String,
}

#[tokio::test]
async fn unquoted_legacy_check_constraint_rebuild_succeeds_without_data_loss()
-> graphql_orm::Result<()> {
    let db = setup(&[
        "CREATE TABLE events (
            id TEXT NOT NULL PRIMARY KEY,
            kind TEXT NOT NULL,
            CONSTRAINT graphql_orm_check_events_kind_one_of CHECK (kind IN ('A', 'B'))
        )",
        "INSERT INTO events (rowid, id, kind) VALUES (11, 'e1', 'A'), (22, 'e2', 'B')",
    ])
    .await?;

    let plan = db
        .schema()
        .plan_migration_to_entities_with_options(
            "upgrade-check",
            "expand legacy unquoted check constraint",
            &[LegacyEventRecord::metadata()],
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(!plan.steps.is_empty());

    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;

    let rows: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT rowid, id, kind FROM events ORDER BY rowid")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![(11, "e1".into(), "A".into()), (22, "e2".into(), "B".into()),]
    );

    sqlx::query("INSERT INTO events (id, kind) VALUES ('e3', 'C')")
        .execute(db.pool())
        .await?;
    assert!(
        sqlx::query("INSERT INTO events (id, kind) VALUES ('e4', 'D')")
            .execute(db.pool())
            .await
            .is_err(),
        "updated CHECK constraint must reject undeclared values"
    );

    let replan = db
        .schema()
        .plan_migration_to_entities_with_options(
            "upgrade-check-replan",
            "verify clean after rebuild",
            &[LegacyEventRecord::metadata()],
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(replan.steps.is_empty(), "{replan:?}");
    Ok(())
}

#[tokio::test]
async fn unquoted_legacy_foreign_key_constraint_rebuild_succeeds_without_data_loss()
-> graphql_orm::Result<()> {
    let db = setup(&[
        "CREATE TABLE parents (id TEXT NOT NULL PRIMARY KEY)",
        "INSERT INTO parents (id) VALUES ('p1')",
        "CREATE TABLE children (
            id TEXT NOT NULL PRIMARY KEY,
            parent_id TEXT NOT NULL,
            CONSTRAINT fk_children_parent_id_parents_id FOREIGN KEY (parent_id) REFERENCES parents(id) ON DELETE RESTRICT
        )",
        "INSERT INTO children (rowid, id, parent_id) VALUES (7, 'c1', 'p1')",
    ])
    .await?;

    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    let table = target
        .tables
        .iter_mut()
        .find(|t| t.table_name == "children")
        .unwrap();
    table.foreign_keys[0].on_delete = DeletePolicy::Cascade;

    let plan = db.schema().plan_migration_with_options(
        "upgrade-fk",
        "update legacy unquoted foreign key policy",
        &current,
        &target,
        PlanOptions::managed_tables_only(),
    )?;
    assert!(!plan.steps.is_empty());

    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;

    let row: (i64, String, String) = sqlx::query_as("SELECT rowid, id, parent_id FROM children")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(row, (7, "c1".into(), "p1".into()));

    let on_delete: String =
        sqlx::query_scalar("SELECT on_delete FROM pragma_foreign_key_list('children')")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(on_delete, "CASCADE");
    clean(&db, &target).await
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "items", schema_policy = "managed")]
struct LegacyInlineCheckItemRecord {
    #[primary_key]
    #[sortable]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[graphql_orm(one_of = ["A", "B", "C"])]
    status: String,
    #[graphql_orm(non_negative, default = "0")]
    version: i64,
}

#[tokio::test]
async fn inline_column_check_constraints_adopt_with_set_checks_and_alter_column()
-> graphql_orm::Result<()> {
    let db = setup(&[
        "CREATE TABLE items (
            id TEXT PRIMARY KEY NOT NULL,
            status TEXT NOT NULL CHECK (status IN ('A', 'B')),
            version INTEGER NOT NULL CHECK (version >= 0)
        )",
        "INSERT INTO items (rowid, id, status, version) VALUES (5, 'i1', 'A', 1), (9, 'i2', 'B', 2)",
    ])
    .await?;

    let plan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "adopt-inline-checks",
            "adopt legacy inline column check constraints",
            &[LegacyInlineCheckItemRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    assert!(
        plan.steps
            .iter()
            .any(|step| matches!(step.step, MigrationStep::SetCheckConstraints { .. })),
        "expected SetCheckConstraints step: {plan:?}"
    );
    assert!(
        plan.steps
            .iter()
            .any(|step| matches!(step.step, MigrationStep::AlterColumn { .. })),
        "expected AlterColumn step: {plan:?}"
    );

    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;

    let rows: Vec<(i64, String, String, i64)> =
        sqlx::query_as("SELECT rowid, id, status, version FROM items ORDER BY rowid")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![
            (5, "i1".into(), "A".into(), 1),
            (9, "i2".into(), "B".into(), 2),
        ]
    );

    // New default on version and expanded status check work.
    sqlx::query("INSERT INTO items (id, status) VALUES ('i3', 'C')")
        .execute(db.pool())
        .await?;
    let default_version: i64 = sqlx::query_scalar("SELECT version FROM items WHERE id = 'i3'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(default_version, 0);

    // New named entity CHECK constraints reject invalid values.
    assert!(
        sqlx::query("INSERT INTO items (id, status, version) VALUES ('bad1', 'D', 0)")
            .execute(db.pool())
            .await
            .is_err(),
        "status check must reject undeclared values"
    );
    assert!(
        sqlx::query("INSERT INTO items (id, status, version) VALUES ('bad2', 'A', -1)")
            .execute(db.pool())
            .await
            .is_err(),
        "version check must reject negative values"
    );

    let replan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "adopt-inline-checks-replan",
            "verify convergence",
            &[LegacyInlineCheckItemRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    assert!(replan.steps.is_empty(), "unexpected drift: {replan:?}");
    Ok(())
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "orders", schema_policy = "managed")]
struct LegacyInlineCheckOrderRecord {
    #[primary_key]
    #[sortable]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[graphql_orm(one_of = ["open", "paid", "closed"])]
    state: String,
    #[unique]
    code: String,
}

#[tokio::test]
async fn inline_column_check_set_checks_only_preserves_other_column_constraints()
-> graphql_orm::Result<()> {
    let db = setup(&[
        "CREATE TABLE orders (
            id TEXT PRIMARY KEY NOT NULL,
            state TEXT CHECK (state IN ('open', 'paid')) NOT NULL,
            code TEXT COLLATE NOCASE UNIQUE CHECK (length(code) >= 2) NOT NULL
        )",
        "INSERT INTO orders (rowid, id, state, code) VALUES (3, 'o1', 'open', 'AB')",
    ])
    .await?;

    let plan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "orders-checks-only",
            "replace inline checks without altering columns",
            &[LegacyInlineCheckOrderRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    assert!(
        plan.steps
            .iter()
            .any(|step| matches!(step.step, MigrationStep::SetCheckConstraints { .. })),
        "expected SetCheckConstraints step: {plan:?}"
    );
    assert!(
        !plan
            .steps
            .iter()
            .any(|step| matches!(step.step, MigrationStep::AlterColumn { .. })),
        "did not expect AlterColumn step: {plan:?}"
    );

    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;

    let row: (i64, String, String, String) =
        sqlx::query_as("SELECT rowid, id, state, code FROM orders")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(row, (3, "o1".into(), "open".into(), "AB".into()));

    // New check allows 'closed' and rejects 'draft'.
    sqlx::query("INSERT INTO orders (id, state, code) VALUES ('o2', 'closed', 'X')")
        .execute(db.pool())
        .await?;
    assert!(
        sqlx::query("INSERT INTO orders (id, state, code) VALUES ('o3', 'draft', 'CD')")
            .execute(db.pool())
            .await
            .is_err()
    );
    // Preserved COLLATE NOCASE UNIQUE on `code` still rejects case-variant duplicates.
    assert!(
        sqlx::query("INSERT INTO orders (id, state, code) VALUES ('o4', 'open', 'ab')")
            .execute(db.pool())
            .await
            .is_err(),
        "COLLATE NOCASE UNIQUE must be preserved when only inline CHECK is removed"
    );

    let replan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "orders-checks-only-replan",
            "verify convergence",
            &[LegacyInlineCheckOrderRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    assert!(replan.steps.is_empty(), "unexpected drift: {replan:?}");
    Ok(())
}

#[tokio::test]
async fn alter_column_only_preserves_retained_inline_check_constraints() -> graphql_orm::Result<()>
{
    for ddl in [
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY NOT NULL,
            balance INTEGER NOT NULL CHECK (balance >= 0)
        )",
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY NOT NULL,
            balance INTEGER NOT NULL CONSTRAINT ck_balance_pos CHECK (balance >= 0)
        )",
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY NOT NULL,
            balance INTEGER CHECK (balance >= 0) NOT NULL CONSTRAINT ck_balance_cap CHECK (balance <= 1000)
        )",
    ] {
        let db = setup(&[
            ddl,
            "INSERT INTO accounts (rowid, id, balance) VALUES (4, 'a1', 50)",
        ])
        .await?;

        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        let balance_col = target
            .tables
            .iter_mut()
            .find(|t| t.table_name == "accounts")
            .unwrap()
            .columns
            .iter_mut()
            .find(|c| c.name == "balance")
            .unwrap();
        balance_col.default = Some("0".to_string());

        let plan = db.schema().plan_migration(
            "accounts-add-default",
            "add default while retaining inline checks",
            &current,
            &target,
        )?;
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(step.step, MigrationStep::AlterColumn { .. })),
            "expected AlterColumn step: {plan:?}"
        );
        assert!(
            !plan
                .steps
                .iter()
                .any(|step| matches!(step.step, MigrationStep::SetCheckConstraints { .. })),
            "did not expect SetCheckConstraints step: {plan:?}"
        );

        db.schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await?;

        let row: (i64, String, i64) =
            sqlx::query_as("SELECT rowid, id, balance FROM accounts")
                .fetch_one(db.pool())
                .await?;
        assert_eq!(row, (4, "a1".into(), 50));

        // Default 0 works.
        sqlx::query("INSERT INTO accounts (id) VALUES ('a2')")
            .execute(db.pool())
            .await?;
        let default_balance: i64 =
            sqlx::query_scalar("SELECT balance FROM accounts WHERE id = 'a2'")
                .fetch_one(db.pool())
                .await?;
        assert_eq!(default_balance, 0);

        // Retained inline CHECK must still be enforced, never silently dropped!
        assert!(
            sqlx::query("INSERT INTO accounts (id, balance) VALUES ('bad', -1)")
                .execute(db.pool())
                .await
                .is_err(),
            "retained inline CHECK must still reject negative balances for DDL: {ddl}"
        );
        if ddl.contains("ck_balance_cap") {
            assert!(
                sqlx::query("INSERT INTO accounts (id, balance) VALUES ('bad_cap', 1001)")
                    .execute(db.pool())
                    .await
                    .is_err(),
                "retained second inline CHECK must still reject values above 1000"
            );
        }

        clean(&db, &target).await?;
    }
    Ok(())
}

#[tokio::test]
async fn inline_check_with_complex_expressions_and_multiple_checks_migrates_cleanly()
-> graphql_orm::Result<()> {
    let db = setup(&[
        r#"CREATE TABLE items (
            id TEXT PRIMARY KEY NOT NULL,
            status TEXT NOT NULL CONSTRAINT ck_status CHECK (status IN ('A', 'B') AND status <> 'CHECK (''x''), DEFAULT 0' /* ) CHECK (fake) */ -- )
            ) CHECK (length([status]) > 0),
            version INTEGER NOT NULL CONSTRAINT ck_ver_min CHECK ((version >= 0)) CHECK (version <= 100)
        )"#,
        "INSERT INTO items (rowid, id, status, version) VALUES (1, 'i1', 'A', 7)",
    ])
    .await?;

    let plan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "complex-inline-checks",
            "migrate complex named and multi inline checks",
            &[LegacyInlineCheckItemRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;

    let row: (i64, String, String, i64) =
        sqlx::query_as("SELECT rowid, id, status, version FROM items")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(row, (1, "i1".into(), "A".into(), 7));

    sqlx::query("INSERT INTO items (id, status, version) VALUES ('i2', 'C', 200)")
        .execute(db.pool())
        .await?;
    assert!(
        sqlx::query("INSERT INTO items (id, status, version) VALUES ('bad', 'D', 0)")
            .execute(db.pool())
            .await
            .is_err()
    );

    let replan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "complex-inline-checks-replan",
            "verify convergence",
            &[LegacyInlineCheckItemRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    assert!(replan.steps.is_empty(), "unexpected drift: {replan:?}");
    Ok(())
}

#[tokio::test]
async fn ambiguous_or_unmodeled_inline_constraints_still_fail_closed() -> graphql_orm::Result<()> {
    // 1. Ambiguous duplicate unnamed inline CHECKs fail closed without altering schema or rows.
    let db = setup(&[
        "CREATE TABLE items (
            id TEXT PRIMARY KEY NOT NULL,
            status TEXT NOT NULL CHECK (status IN ('A', 'B')) CHECK (status IN ('A', 'B')),
            version INTEGER NOT NULL CHECK (version >= 0)
        )",
        "INSERT INTO items (rowid, id, status, version) VALUES (2, 'i1', 'A', 1)",
    ])
    .await?;

    let plan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "ambiguous-inline-checks",
            "should fail closed on duplicate unnamed checks",
            &[LegacyInlineCheckItemRecord::metadata()],
            PlanOptions::managed_tables_only(),
            &OpaqueIndexReplacements::default(),
        )
        .await?;
    let before: Vec<(String, String)> =
        sqlx::query_as("SELECT name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
            .fetch_all(db.pool())
            .await?;
    let err = db
        .schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                record_history: false,
                ..Default::default()
            },
        )
        .await
        .expect_err("duplicate unnamed inline CHECKs must fail closed");
    assert!(
        err.to_string().contains("UnsupportedCapability"),
        "expected UnsupportedCapability, got: {err}"
    );
    let after: Vec<(String, String)> =
        sqlx::query_as("SELECT name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(after, before);

    // 2. Altering a column that also carries an unmodeled COLLATE NOCASE still fails closed.
    let db_collate = setup(&[
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY NOT NULL,
            code TEXT COLLATE NOCASE NOT NULL CHECK (length(code) > 0)
        )",
        "INSERT INTO accounts (id, code) VALUES ('a1', 'abc')",
    ])
    .await?;
    let current = introspect_sqlite_schema(db_collate.pool()).await?;
    let mut target = current.clone();
    target.tables[0]
        .columns
        .iter_mut()
        .find(|c| c.name == "code")
        .unwrap()
        .default = Some("'x'".to_string());
    let plan_collate = db_collate.schema().plan_migration(
        "refuse-unmodeled-collate",
        "alter column with unmodeled collate",
        &current,
        &target,
    )?;
    let err_collate = db_collate
        .schema()
        .apply_migration(
            &plan_collate,
            ApplyOptions {
                record_history: false,
                ..Default::default()
            },
        )
        .await
        .expect_err("altering column with unmodeled COLLATE NOCASE must fail closed");
    assert!(
        err_collate.to_string().contains("UnsupportedCapability"),
        "expected UnsupportedCapability, got: {err_collate}"
    );
    Ok(())
}
