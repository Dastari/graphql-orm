#![cfg(any(feature = "sqlite", feature = "postgres"))]

use graphql_orm::GraphQLSchemaEntity;
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::*;

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "owned_notes",
        plural = "Notes",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    all(feature = "postgres", not(feature = "sqlite")),
    graphql_entity(
        backend = "postgres",
        table = "owned_notes",
        plural = "Notes",
        default_sort = "id ASC"
    )
)]
struct Note {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[filterable(type = "string")]
    label: String,
    #[graphql_orm(default = "7")]
    score: i64,
    optional: Option<String>,
}

fn schema() -> ValidatedRuntimeSchema {
    RuntimeSchema::from_static_entities(&[Note::metadata()])
        .unwrap()
        .validate()
        .unwrap()
}
fn target<B: RuntimeMigrationBackend>() -> OwnedSchemaModel {
    schema()
        .physical_schema::<B>(RuntimeMigrationLimits::default())
        .unwrap()
}
fn ownership() -> ManagedTableSet {
    ManagedTableSet::new(["owned_notes".into()]).unwrap()
}
fn rejected(error: RuntimeMigrationError, code: RuntimeMigrationDiagnosticCode) {
    assert!(
        matches!(error, RuntimeMigrationError::Diagnostics(ref d) if d.0.iter().any(|d| d.code == code)),
        "{error:?}"
    );
}

#[test]
fn canonical_owned_storage_matches_static_target_and_legacy_hash() {
    let static_target = SchemaModel::from_entities(&[Note::metadata()]);
    let owned = OwnedSchemaModel::from(&static_target);
    assert_eq!(owned.stable_hash(), static_target.stable_hash());
    #[cfg(feature = "sqlite")]
    assert_eq!(
        static_target.stable_hash(),
        "e7b75c205412e474",
        "legacy 0.33.3 physical hash format"
    );
    #[cfg(feature = "sqlite")]
    assert_eq!(
        target::<SqliteBackend>().stable_hash(),
        static_target.stable_hash()
    );
    #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
    assert_eq!(
        target::<PostgresBackend>().stable_hash(),
        static_target.stable_hash()
    );
    assert!(OwnedSchemaModel::default().tables().is_empty());
}

#[test]
fn unsupported_generation_and_conversion_limits_are_structured() {
    let mut definition = schema().schema().clone();
    definition.collections[0].fields[0].generated = true;
    let schema = definition.validate().unwrap();
    #[cfg(feature = "sqlite")]
    type B = SqliteBackend;
    #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
    type B = PostgresBackend;
    let error = schema
        .physical_schema::<B>(RuntimeMigrationLimits::default())
        .unwrap_err();
    assert_eq!(
        error.0[0].code,
        RuntimeMigrationDiagnosticCode::UnsupportedGeneration
    );
    let error = target::<B>()
        .with_static_entities(&[Note::metadata()])
        .unwrap_err();
    assert_eq!(
        error.0[0].code,
        RuntimeMigrationDiagnosticCode::TargetCollision
    );
    let error = self::schema()
        .physical_schema::<B>(RuntimeMigrationLimits {
            max_target_bytes: 1,
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(
        error.0[0].code,
        RuntimeMigrationDiagnosticCode::LimitExceeded
    );
    assert!(ManagedTableSet::new(["__graphql_orm_migrations".into()]).is_err());
    assert!(ManagedTableSet::new(["owned_notes".into(), "owned_notes".into()]).is_err());
}

#[cfg(feature = "sqlite")]
async fn sqlite() -> Database<SqliteBackend> {
    Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap()
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_read_only_plan_shared_apply_noop_and_public_rename()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let target = target::<SqliteBackend>();
    let ownership = ownership();
    let manager = db.schema();
    let plan = manager
        .plan_owned_migration(
            "v1",
            "owned notes",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    let static_plan = manager
        .plan_migration_to_entities("static", "same", &[Note::metadata()])
        .await?;
    assert_eq!(plan.statements(), static_plan.statements);
    assert_eq!(
        static_plan.plan_hash, "20e6f11d31144511",
        "legacy 0.33.3 plan hash format"
    );
    assert_eq!(
        plan.steps().iter().map(|s| s.risk()).collect::<Vec<_>>(),
        static_plan.steps.iter().map(|s| s.risk).collect::<Vec<_>>()
    );
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(
        before, 0,
        "planning must not create application or history tables"
    );
    manager
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                additive_only: true,
                ..Default::default()
            },
        )
        .await?;
    sqlx::query("INSERT INTO owned_notes(id,label) VALUES ('a','kept')")
        .execute(db.pool())
        .await?;
    let stored: (i64, Option<String>) =
        sqlx::query_as("SELECT score, optional FROM owned_notes WHERE id = 'a'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(stored, (7, None));
    let noop = manager
        .plan_owned_migration("v1", "replan", &target, &ownership, PlanOptions::strict())
        .await?;
    assert!(noop.steps().is_empty());
    assert!(noop.statements().is_empty());
    assert!(
        manager
            .apply_owned_migration(&noop, Default::default())
            .await?
            .already_applied
    );
    let static_noop = manager
        .plan_migration_to_entities("static", "same", &[Note::metadata()])
        .await?;
    assert!(
        static_noop.steps.is_empty(),
        "owned-to-static replan: {static_noop:?}"
    );
    let mut renamed = schema().schema().clone();
    renamed.collections[0].api_type_name = "RenamedNote".into();
    renamed.collections[0].api_plural_name = "RenamedNotes".into();
    renamed.collections[0].fields[1].api_name = "renamedLabel".into();
    let renamed = renamed
        .validate()?
        .physical_schema::<SqliteBackend>(Default::default())?;
    let renamed_plan = manager
        .plan_owned_migration(
            "rename",
            "public only",
            &renamed,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(renamed_plan.steps().is_empty());
    assert!(renamed_plan.statements().is_empty());
    let value: String = sqlx::query_scalar("SELECT label FROM owned_notes WHERE id='a'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(value, "kept");
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_guards_baseline_removed_ownership_and_rollback()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let target = target::<SqliteBackend>();
    let ownership = ownership();
    let manager = db.schema();
    let initial = manager
        .plan_owned_migration("v1", "create", &target, &ownership, PlanOptions::strict())
        .await?;
    let wrong = ManagedTableSet::new(["different_table".into()])?;
    rejected(
        manager
            .plan_owned_migration("v1", "wrong", &target, &wrong, PlanOptions::strict())
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::OwnershipMismatch,
    );
    manager
        .apply_owned_migration(&initial, Default::default())
        .await?;
    sqlx::query("CREATE TABLE external_data(id TEXT PRIMARY KEY NOT NULL)")
        .execute(db.pool())
        .await?;
    let noop = manager
        .plan_owned_migration("noop", "scope", &target, &ownership, PlanOptions::strict())
        .await?;
    assert!(noop.steps().is_empty());
    sqlx::query("ALTER TABLE external_data ADD COLUMN extra TEXT")
        .execute(db.pool())
        .await?;
    rejected(
        manager
            .apply_owned_migration(&noop, Default::default())
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::BaselineMismatch,
    );
    let removed = manager
        .plan_owned_migration(
            "drop",
            "removed but still owned",
            &OwnedSchemaModel::default(),
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert_eq!(removed.steps().len(), 1);
    assert_eq!(removed.steps()[0].risk(), MigrationRisk::Destructive);
    assert!(
        manager
            .apply_owned_migration(&removed, Default::default())
            .await
            .is_err()
    );
    let ignored = manager
        .plan_owned_migration(
            "ignore",
            "legacy option",
            &OwnedSchemaModel::default(),
            &ownership,
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(ignored.steps().is_empty());
    sqlx::query("INSERT INTO owned_notes(id,label) VALUES ('a','kept')")
        .execute(db.pool())
        .await?;
    let mut definition = schema().schema().clone();
    definition.collections[0].fields.push(RuntimeField {
        description: None,
        classification: None,
        export: None,
        id: FieldId::new("required")?,
        api_name: "required".into(),
        physical_column: "required".into(),
        value_kind: RuntimeValueKind::String,
        nullable: false,
        unique: false,
        filterable: false,
        sortable: false,
        generated: false,
        default: None,
        format: None,
        auto_timestamp: None,
        auto_actor: None,
    });
    let upgrade = definition
        .validate()?
        .physical_schema::<SqliteBackend>(Default::default())?;
    let plan = manager
        .plan_owned_migration(
            "fail",
            "cannot fill required column",
            &upgrade,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(
        manager
            .apply_owned_migration(&plan, Default::default())
            .await
            .is_err()
    );
    let row: String = sqlx::query_scalar("SELECT label FROM owned_notes WHERE id='a'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(row, "kept");
    let exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name='external_data'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(exists, 1);
    let drop = manager
        .plan_owned_migration(
            "drop",
            "review",
            &OwnedSchemaModel::default(),
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(
            &drop,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;
    let exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name='external_data'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(exists, 1);
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_owned_static_noop_baseline_and_host_rls_preservation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-migrations")?;
    let db = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    let target = target::<PostgresBackend>();
    let ownership = ownership();
    let manager = db.schema();
    let initial = manager
        .plan_owned_migration("v1", "create", &target, &ownership, PlanOptions::strict())
        .await?;
    let tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema=current_schema()",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(tables, 0);
    let static_plan = manager
        .plan_migration_to_entities("static", "same", &[Note::metadata()])
        .await?;
    assert_eq!(initial.statements(), static_plan.statements);
    manager
        .apply_owned_migration(&initial, Default::default())
        .await?;
    let no_op = manager
        .plan_owned_migration("v1", "replan", &target, &ownership, PlanOptions::strict())
        .await?;
    assert!(no_op.steps().is_empty(), "{no_op:?}");
    assert!(
        manager
            .apply_owned_migration(&no_op, Default::default())
            .await?
            .already_applied
    );
    assert!(
        manager
            .plan_migration_to_entities("static", "same", &[Note::metadata()])
            .await?
            .steps
            .is_empty()
    );
    for sql in [
        "CREATE ROLE owned_reader NOLOGIN",
        "GRANT SELECT ON owned_notes TO owned_reader",
        "ALTER TABLE owned_notes ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE owned_notes FORCE ROW LEVEL SECURITY",
        "CREATE POLICY host_policy ON owned_notes FOR SELECT TO owned_reader USING (id='allowed')",
        "CREATE TABLE system_journal(id TEXT PRIMARY KEY NOT NULL, note_id TEXT REFERENCES owned_notes(id) ON DELETE RESTRICT)",
        "ALTER TABLE system_journal ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE system_journal FORCE ROW LEVEL SECURITY",
        "CREATE POLICY journal_policy ON system_journal USING (false)",
        "CREATE FUNCTION host_helper() RETURNS integer LANGUAGE SQL AS 'SELECT 42'",
        "INSERT INTO owned_notes(id,label) VALUES ('allowed','public'),('denied','secret')",
    ] {
        sqlx::query(sql).execute(db.pool()).await?;
    }
    let snapshot = |pool: sqlx::PgPool| async move {
        sqlx::query_as::<_, (String, bool, bool, String, Option<String>)>("SELECT c.relname,c.relrowsecurity,c.relforcerowsecurity,pg_get_userbyid(c.relowner)::text,c.relacl::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema() AND c.relkind='r' AND c.relname IN ('owned_notes','system_journal') ORDER BY c.relname").fetch_all(&pool).await
    };
    let before = snapshot(db.pool().clone()).await?;
    let policies_before: Vec<(String,String,String)> = sqlx::query_as("SELECT tablename,policyname,qual FROM pg_policies WHERE schemaname=current_schema() ORDER BY tablename,policyname").fetch_all(db.pool()).await?;
    let mut definition = schema().schema().clone();
    let score = definition.collections[0].fields[2].id.clone();
    definition.collections[0].indexes.push(RuntimeIndex {
        id: IndexId::new("score_index")?,
        name: "idx_owned_score".into(),
        fields: vec![score],
        unique: false,
    });
    let upgraded_schema = definition.validate()?;
    let upgrade = upgraded_schema.physical_schema::<PostgresBackend>(Default::default())?;
    let plan = manager
        .plan_owned_migration(
            "v2",
            "new index preserves host RLS",
            &upgrade,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                additive_only: true,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(before, snapshot(db.pool().clone()).await?);
    let policies_after: Vec<(String,String,String)> = sqlx::query_as("SELECT tablename,policyname,qual FROM pg_policies WHERE schemaname=current_schema() ORDER BY tablename,policyname").fetch_all(db.pool()).await?;
    assert_eq!(policies_before, policies_after);
    let helper: i32 = sqlx::query_scalar("SELECT host_helper()")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(helper, 42);
    let mut tx = db.pool().begin().await?;
    sqlx::query("SET LOCAL ROLE owned_reader")
        .execute(&mut *tx)
        .await?;
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM owned_notes ORDER BY id")
        .fetch_all(&mut *tx)
        .await?;
    assert_eq!(ids, ["allowed"]);
    tx.rollback().await?;
    let certificate = manager
        .runtime_mutation_environment(std::sync::Arc::new(upgraded_schema), &upgrade, &ownership)
        .await?;
    assert_eq!(
        certificate.incoming_dependencies("owned_notes")[0].source_table,
        "system_journal"
    );
    let noop = manager
        .plan_owned_migration(
            "noop",
            "baseline",
            &upgrade,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    sqlx::query("ALTER TABLE system_journal ADD COLUMN extra TEXT")
        .execute(db.pool())
        .await?;
    rejected(
        manager
            .apply_owned_migration(&noop, Default::default())
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::BaselineMismatch,
    );
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_reverse_origin_plan_limits_and_rebuild_preservation_guards()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let manager = db.schema();
    let static_plan = manager
        .plan_migration_to_entities("static", "static origin", &[Note::metadata()])
        .await?;
    manager
        .apply_migration(&static_plan, Default::default())
        .await?;
    let owned = target::<SqliteBackend>();
    let ownership = ownership();
    let noop = manager
        .plan_owned_migration(
            "owned",
            "owned origin",
            &owned,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(noop.steps().is_empty());
    rejected(
        manager
            .apply_owned_migration(
                &noop,
                ApplyOptions {
                    expected_current_schema_hash: Some("wrong".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::BaselineMismatch,
    );
    let removed = manager
        .plan_owned_migration(
            "drop",
            "guard",
            &OwnedSchemaModel::default(),
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(
        manager
            .apply_owned_migration(
                &removed,
                ApplyOptions {
                    allow_destructive: true,
                    additive_only: true,
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    let empty_db = sqlite().await;
    let bounded = schema().physical_schema::<SqliteBackend>(RuntimeMigrationLimits {
        max_plan_steps: 0,
        ..Default::default()
    })?;
    rejected(
        empty_db
            .schema()
            .plan_owned_migration(
                "bounded",
                "limits retained",
                &bounded,
                &ownership,
                PlanOptions::strict(),
            )
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::LimitExceeded,
    );
    let mut definition = schema().schema().clone();
    definition.collections[0].fields[1].nullable = true; // controlled SQLite rebuild
    let nullable = definition
        .validate()?
        .physical_schema::<SqliteBackend>(Default::default())?;
    sqlx::query("CREATE TRIGGER host_trigger AFTER INSERT ON owned_notes BEGIN SELECT 1; END")
        .execute(db.pool())
        .await?;
    rejected(
        manager
            .plan_owned_migration(
                "rebuild",
                "preserve host trigger",
                &nullable,
                &ownership,
                PlanOptions::strict(),
            )
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
    );
    sqlx::query("DROP TRIGGER host_trigger")
        .execute(db.pool())
        .await?;
    sqlx::query("CREATE TABLE __graphql_orm_owned_notes_new(id TEXT)")
        .execute(db.pool())
        .await?;
    rejected(
        manager
            .plan_owned_migration(
                "rebuild",
                "temporary name collision",
                &nullable,
                &ownership,
                PlanOptions::strict(),
            )
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::OwnershipMismatch,
    );
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE name='__graphql_orm_owned_notes_new'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(exists, 1, "owned planning must not run global cleanup");
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_composite_keys_all_runtime_types_and_timestamp_defaults()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let mut definition = schema().schema().clone();
    let collection = &mut definition.collections[0];
    collection.primary_key = vec![
        collection.fields[1].id.clone(),
        collection.fields[0].id.clone(),
    ];
    collection.indexes.clear();
    collection.fields[1].filterable = false;
    for (id, kind, nullable, generated, default) in [
        (
            "boolean",
            RuntimeValueKind::Boolean,
            false,
            false,
            Some(RuntimeDefault::Literal("true".into())),
        ),
        ("float", RuntimeValueKind::Float, true, false, None),
        ("uuid", RuntimeValueKind::Uuid, false, true, None),
        ("json", RuntimeValueKind::Json, true, false, None),
        ("bytes", RuntimeValueKind::Bytes, true, false, None),
        (
            "datetime",
            RuntimeValueKind::DateTime,
            false,
            true,
            Some(RuntimeDefault::CurrentTimestamp),
        ),
        (
            "epoch",
            RuntimeValueKind::Integer,
            false,
            true,
            Some(RuntimeDefault::CurrentTimestamp),
        ),
    ] {
        collection.fields.push(RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: FieldId::new(id)?,
            api_name: id.into(),
            physical_column: id.into(),
            value_kind: kind,
            nullable,
            unique: false,
            filterable: false,
            sortable: false,
            generated,
            default,
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        });
    }
    let target = definition
        .validate()?
        .physical_schema::<SqliteBackend>(Default::default())?;
    let ownership = ownership();
    assert_eq!(target.tables()[0].primary_keys(), ["label", "id"]);
    let manager = db.schema();
    let plan = manager
        .plan_owned_migration(
            "types",
            "types and ordered composite key",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    sqlx::query("INSERT INTO owned_notes(id,label,uuid) VALUES ('id','label',?)")
        .bind(graphql_orm::uuid::Uuid::new_v4().to_string())
        .execute(db.pool())
        .await?;
    let row: (String, i64, i64) =
        sqlx::query_as("SELECT datetime, epoch, boolean FROM owned_notes")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(row.0.len(), 27);
    assert!(row.0.ends_with('Z'));
    assert_eq!(RuntimeDateTime::parse(&row.0)?.as_str(), row.0);
    assert!(row.1 > 0);
    assert_eq!(row.2, 1);
    let noop = manager
        .plan_owned_migration(
            "noop",
            "reverse key order retained",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(noop.steps().is_empty(), "{noop:?}");
    Ok(())
}

#[cfg(feature = "sqlite")]
#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "host_journal",
    plural = "HostJournal",
    default_sort = "id ASC",
    append_only = true,
    read_policy = "journal_private"
)]
struct HostJournal {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    note_id: String,
}
#[cfg(feature = "sqlite")]
fn build_system_metadata() -> EntityMetadata {
    let mut metadata = HostJournal::metadata().clone();
    // Static system metadata can bind directly to stable runtime physical names.
    metadata.relations = vec![RelationMetadata {
        has_source_condition: false,
        has_target_condition: false,
        key_visibility: &[RelationKeyVisibility::Public],
        is_readable: true,
        field_name: "note",
        target_type: "owned_notes",
        source_column: "note_id",
        target_column: "id",
        source_columns: &["note_id"],
        target_columns: &["id"],
        is_multiple: false,
        emit_foreign_key: true,
        on_delete: DeletePolicy::Restrict,
        propagate_change: RelationChangePropagation::None,
        search_fields: None,
    }]
    .into_boxed_slice();
    metadata
}
#[cfg(feature = "sqlite")]
fn system_metadata() -> &'static EntityMetadata {
    static METADATA: std::sync::LazyLock<EntityMetadata> =
        std::sync::LazyLock::new(build_system_metadata);
    &METADATA
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_composed_static_system_target_dependencies_and_policy_metadata()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let metadata = system_metadata();
    let composed = target::<SqliteBackend>().with_static_entities(&[metadata])?;
    let ownership = ManagedTableSet::new(["owned_notes".into(), "host_journal".into()])?;
    let manager = db.schema();
    let plan = manager
        .plan_owned_migration(
            "composed",
            "runtime plus journal",
            &composed,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    let static_plan = manager
        .plan_migration_to_entities("static", "equivalent", &[Note::metadata(), metadata])
        .await?;
    assert_eq!(plan.statements(), static_plan.statements);
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    let environment = manager
        .runtime_mutation_environment(std::sync::Arc::new(schema()), &composed, &ownership)
        .await?;
    assert_eq!(
        environment.incoming_dependencies("owned_notes")[0].source_table,
        "host_journal"
    );
    assert_eq!(
        environment.incoming_dependencies("owned_notes")[0].on_delete,
        DeletePolicy::Restrict
    );
    assert_eq!(metadata.read_policy, Some("journal_private"));
    assert!(
        manager
            .plan_owned_migration(
                "noop",
                "replan",
                &composed,
                &ownership,
                PlanOptions::strict()
            )
            .await?
            .steps()
            .is_empty()
    );
    assert!(
        manager
            .plan_migration_to_entities("static", "replan", &[Note::metadata(), metadata])
            .await?
            .steps
            .is_empty()
    );
    sqlx::query("INSERT INTO owned_notes(id,label) VALUES ('a','kept')")
        .execute(db.pool())
        .await?;
    sqlx::query("INSERT INTO host_journal(id,note_id) VALUES ('j','a')")
        .execute(db.pool())
        .await?;
    assert!(
        sqlx::query("UPDATE host_journal SET note_id='a'")
            .execute(db.pool())
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM owned_notes WHERE id='a'")
            .execute(db.pool())
            .await
            .is_err()
    );
    // Reserved host infrastructure dependencies are also included, not filtered away.
    sqlx::query("CREATE TABLE __graphql_orm_custom_link(id TEXT PRIMARY KEY NOT NULL,note_id TEXT REFERENCES owned_notes(id) ON DELETE CASCADE)").execute(db.pool()).await?;
    let environment = manager
        .runtime_mutation_environment(std::sync::Arc::new(schema()), &composed, &ownership)
        .await?;
    assert!(
        environment
            .incoming_dependencies("owned_notes")
            .iter()
            .any(|dep| dep.source_table == "__graphql_orm_custom_link"
                && dep.on_delete == DeletePolicy::Cascade)
    );
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_competing_baselines_destructive_guards_and_atomic_failure()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("owned-migration-guards")?;
    let db = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    let manager = db.schema();
    let target = target::<PostgresBackend>();
    let ownership = ownership();
    let first = manager
        .plan_owned_migration(
            "first",
            "same baseline",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    let competing = manager
        .plan_owned_migration(
            "second",
            "same baseline",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&first, Default::default())
        .await?;
    rejected(
        manager
            .apply_owned_migration(&competing, Default::default())
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::BaselineMismatch,
    );
    let drop = manager
        .plan_owned_migration(
            "drop",
            "explicit removal",
            &OwnedSchemaModel::default(),
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(
        manager
            .apply_owned_migration(&drop, Default::default())
            .await
            .is_err()
    );
    assert!(
        manager
            .apply_owned_migration(
                &drop,
                ApplyOptions {
                    allow_destructive: true,
                    additive_only: true,
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    sqlx::query("INSERT INTO owned_notes(id,label) VALUES ('a','kept')")
        .execute(db.pool())
        .await?;
    let mut definition = schema().schema().clone();
    definition.collections[0].fields.push(RuntimeField {
        description: None,
        classification: None,
        export: None,
        id: FieldId::new("required")?,
        api_name: "required".into(),
        physical_column: "required".into(),
        value_kind: RuntimeValueKind::String,
        nullable: false,
        unique: false,
        filterable: false,
        sortable: false,
        generated: false,
        default: None,
        format: None,
        auto_timestamp: None,
        auto_actor: None,
    });
    let target = definition
        .validate()?
        .physical_schema::<PostgresBackend>(Default::default())?;
    let fail = manager
        .plan_owned_migration(
            "fail",
            "required on existing row",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(
        manager
            .apply_owned_migration(&fail, Default::default())
            .await
            .is_err()
    );
    let row: String = sqlx::query_scalar("SELECT label FROM owned_notes WHERE id='a'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(row, "kept");
    let history: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version='fail'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(history, 0);
    let drop = manager
        .plan_owned_migration(
            "drop",
            "guarded removal",
            &OwnedSchemaModel::default(),
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(
            &drop,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

#[cfg(feature = "sqlite")]
#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "legacy_times", plural = "LegacyTimes")]
struct LegacyTime {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[date_field]
    #[graphql_orm(default = "unixepoch()")]
    created_at: String,
}
#[cfg(feature = "sqlite")]
#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "new_times", plural = "NewTimes")]
struct NewTime {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[date_field]
    created_at: String,
}

#[cfg(feature = "sqlite")]
#[test]
fn implicit_text_datetime_default_converts_to_runtime_timestamp() {
    let runtime = RuntimeSchema::from_static_entities(&[NewTime::metadata()])
        .unwrap()
        .validate()
        .unwrap();
    let target = runtime
        .physical_schema::<SqliteBackend>(Default::default())
        .unwrap();
    let field = target.tables()[0]
        .columns()
        .iter()
        .find(|c| c.name == "created_at")
        .unwrap();
    assert!(field.default.as_deref().unwrap().starts_with("strftime("));
}

#[cfg(feature = "sqlite")]
#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "integer_times",
    plural = "IntegerTimes",
    default_sort = "id ASC"
)]
struct IntegerTime {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    created_at: i64,
}
#[cfg(feature = "sqlite")]
#[test]
fn legacy_datetime_default_conversion_fails_closed_without_changing_static_storage() {
    let static_target = SchemaModel::from_entities(&[LegacyTime::metadata()]);
    let legacy = static_target.tables[0]
        .columns
        .iter()
        .find(|c| c.name == "created_at")
        .unwrap();
    assert_eq!(legacy.default.as_deref(), Some("unixepoch()"));
    let error = RuntimeSchema::from_static_entities(&[LegacyTime::metadata()]).unwrap_err();
    let diagnostic = error
        .diagnostics()
        .iter()
        .find(|d| d.code == RuntimeSchemaDiagnosticCode::UnsupportedDefault)
        .unwrap();
    assert_eq!(
        diagnostic.collection.as_ref().map(CollectionId::as_str),
        Some("legacy_times")
    );
    assert_eq!(diagnostic.subject.as_deref(), Some("created_at"));
    assert!(diagnostic.message.contains("epoch-second datetime"));
    assert!(diagnostic.message.contains("RFC3339/native timestamp"));

    let runtime = RuntimeSchema::from_static_entities(&[IntegerTime::metadata()])
        .unwrap()
        .validate()
        .unwrap();
    let target = runtime
        .physical_schema::<SqliteBackend>(Default::default())
        .unwrap();
    let column = target.tables()[0]
        .columns()
        .iter()
        .find(|c| c.name == "created_at")
        .unwrap();
    assert_eq!(column.sql_type, "INTEGER");
    assert_eq!(column.default.as_deref(), Some("unixepoch()"));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_plans_reject_unrepresentable_indexes()
-> Result<(), Box<dyn std::error::Error>> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    let db = Database::<SqliteBackend>::new(pool);
    let manager = db.schema();
    let target = target::<SqliteBackend>();
    let initial = manager
        .plan_owned_migration(
            "initial",
            "owned",
            &target,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&initial, ApplyOptions::default())
        .await?;
    for sql in [
        "CREATE INDEX unsupported ON owned_notes(label) WHERE score > 0",
        "CREATE INDEX unsupported ON owned_notes(label COLLATE NOCASE)",
        "CREATE INDEX unsupported ON owned_notes(lower(label))",
    ] {
        sqlx::query(sql).execute(db.pool()).await?;
        rejected(
            manager
                .plan_owned_migration(
                    "unsafe",
                    "cannot preserve",
                    &target,
                    &ownership(),
                    PlanOptions::strict(),
                )
                .await
                .unwrap_err(),
            RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
        );
        let retained: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name='unsupported'")
                .fetch_one(db.pool())
                .await?;
        assert_eq!(
            retained, 1,
            "planning does not alter unsupported catalog state"
        );
        sqlx::query("DROP INDEX unsupported")
            .execute(db.pool())
            .await?;
    }
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_owned_plans_reject_unrepresentable_indexes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("owned-index-guards")?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&owned.url)
        .await?;
    let db = Database::<PostgresBackend>::new(pool);
    let manager = db.schema();
    let target = target::<PostgresBackend>();
    let initial = manager
        .plan_owned_migration(
            "initial",
            "owned",
            &target,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&initial, ApplyOptions::default())
        .await?;
    for sql in [
        "CREATE INDEX unsupported ON owned_notes(label) WHERE score > 0",
        "CREATE INDEX unsupported ON owned_notes(lower(label))",
        "CREATE INDEX unsupported ON owned_notes(label COLLATE \"C\")",
        "CREATE INDEX unsupported ON owned_notes(label DESC NULLS LAST)",
        "CREATE INDEX unsupported ON owned_notes(label) INCLUDE (score)",
        "CREATE INDEX unsupported ON owned_notes(label text_pattern_ops)",
    ] {
        sqlx::query(sql).execute(db.pool()).await?;
        rejected(
            manager
                .plan_owned_migration(
                    "unsafe",
                    "cannot preserve",
                    &target,
                    &ownership(),
                    PlanOptions::strict(),
                )
                .await
                .unwrap_err(),
            RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
        );
        let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_indexes WHERE schemaname=current_schema() AND indexname='unsupported'").fetch_one(db.pool()).await?;
        assert_eq!(retained, 1);
        sqlx::query("DROP INDEX unsupported")
            .execute(db.pool())
            .await?;
    }
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

#[test]
fn static_quoted_literal_defaults_convert_losslessly() {
    let mut metadata = Note::metadata().clone();
    metadata
        .fields
        .iter_mut()
        .find(|f| f.name == "label")
        .unwrap()
        .default = Some("'a''b'");
    let static_target = SchemaModel::from_entities(&[&metadata]);
    let runtime = RuntimeSchema::from_static_entities(&[&metadata])
        .unwrap()
        .validate()
        .unwrap();
    #[cfg(feature = "sqlite")]
    let owned = runtime
        .physical_schema::<SqliteBackend>(Default::default())
        .unwrap();
    #[cfg(all(feature = "postgres", not(feature = "sqlite")))]
    let owned = runtime
        .physical_schema::<PostgresBackend>(Default::default())
        .unwrap();
    assert_eq!(owned.stable_hash(), static_target.stable_hash());
    assert_eq!(
        owned.tables()[0]
            .columns()
            .iter()
            .find(|c| c.name == "label")
            .unwrap()
            .default
            .as_deref(),
        Some("'a''b'")
    );
    metadata
        .fields
        .iter_mut()
        .find(|f| f.name == "label")
        .unwrap()
        .default = Some("'a'b'");
    let diagnostics = RuntimeSchema::from_static_entities(&[&metadata]).unwrap_err();
    assert!(diagnostics.diagnostics().iter().any(|d| d.code
        == RuntimeSchemaDiagnosticCode::UnsupportedDefault
        && d.subject.as_deref() == Some("label")));
}

#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(backend = "sqlite", table = "fk_sources", plural = "FkSources")
)]
#[cfg_attr(
    all(feature = "postgres", not(feature = "sqlite")),
    graphql_entity(backend = "postgres", table = "fk_sources", plural = "FkSources")
)]
struct FkSource {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    parent_id: String,
    label: String,
}

fn fk_target() -> OwnedSchemaModel {
    let mut metadata = FkSource::metadata().clone();
    metadata.relations = vec![RelationMetadata {
        has_source_condition: false,
        has_target_condition: false,
        key_visibility: &[RelationKeyVisibility::Public],
        is_readable: true,
        field_name: "parent",
        target_type: "owned_notes",
        source_column: "parent_id",
        target_column: "id",
        source_columns: &["parent_id"],
        target_columns: &["id"],
        is_multiple: false,
        emit_foreign_key: true,
        on_delete: DeletePolicy::Restrict,
        propagate_change: RelationChangePropagation::None,
        search_fields: None,
    }]
    .into_boxed_slice();
    let mut model = SchemaModel::from_entities(&[Note::metadata(), &metadata]);
    model
        .tables
        .iter_mut()
        .find(|t| t.table_name == "fk_sources")
        .unwrap()
        .columns
        .iter_mut()
        .find(|c| c.name == "parent_id")
        .unwrap()
        .default = Some("'fallback'".into());
    // This unrelated column alteration requires a SQLite source-table rebuild.
    model
        .tables
        .iter_mut()
        .find(|t| t.table_name == "fk_sources")
        .unwrap()
        .columns
        .iter_mut()
        .find(|c| c.name == "label")
        .unwrap()
        .nullable = true;
    OwnedSchemaModel::from(&model)
}

fn rejected_fk(error: RuntimeMigrationError, source: &str) {
    match error {
        RuntimeMigrationError::Diagnostics(d) => {
            assert_eq!(
                d.0[0].code,
                RuntimeMigrationDiagnosticCode::UnsupportedForeignKey
            );
            assert!(d.0[0].subject.as_ref().unwrap().contains(source), "{d:?}");
            assert!(d.0[0].collection.is_none());
        }
        other => panic!("expected structured FK rejection, got {other:?}"),
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_fk_semantics_reject_rebuild_and_incoming_certification()
-> Result<(), Box<dyn std::error::Error>> {
    for clause in [
        "ON DELETE SET DEFAULT",
        "ON DELETE RESTRICT ON UPDATE CASCADE",
        "ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED",
        "ON DELETE NO ACTION",
    ] {
        let db = sqlite().await;
        let manager = db.schema();
        let parent = target::<SqliteBackend>();
        let plan = manager
            .plan_owned_migration(
                "parent",
                "fixture",
                &parent,
                &ownership(),
                PlanOptions::strict(),
            )
            .await?;
        manager
            .apply_owned_migration(&plan, Default::default())
            .await?;
        let create = format!(
            "CREATE TABLE fk_sources(id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL DEFAULT 'fallback', label TEXT NOT NULL, FOREIGN KEY(parent_id) REFERENCES owned_notes(id) {clause})"
        );
        sqlx::query(&create).execute(db.pool()).await?;
        sqlx::query("CREATE INDEX idx_fk_sources_parent_id ON fk_sources(parent_id)")
            .execute(db.pool())
            .await?;
        sqlx::query(
            "INSERT INTO owned_notes(id,label) VALUES('parent','parent'),('fallback','fallback')",
        )
        .execute(db.pool())
        .await?;
        sqlx::query(
            "INSERT INTO fk_sources(id,parent_id,label) VALUES('child','parent','history')",
        )
        .execute(db.pool())
        .await?;
        let before: String =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name='fk_sources'")
                .fetch_one(db.pool())
                .await?;
        let managed = ManagedTableSet::new(["owned_notes".into(), "fk_sources".into()])?;
        rejected_fk(
            manager
                .plan_owned_migration(
                    "rebuild",
                    "change label only",
                    &fk_target(),
                    &managed,
                    PlanOptions::strict(),
                )
                .await
                .unwrap_err(),
            "fk_sources",
        );
        rejected_fk(
            manager
                .validate_owned_schema(&fk_target(), &managed)
                .await
                .unwrap_err(),
            "fk_sources",
        );
        // The source is now unowned, yet its incoming modifying/deferrable FK must
        // still prevent an unsafe mutation certificate for the runtime parent.
        rejected_fk(
            manager
                .runtime_mutation_environment(std::sync::Arc::new(schema()), &parent, &ownership())
                .await
                .unwrap_err(),
            "fk_sources",
        );
        let after: String =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name='fk_sources'")
                .fetch_one(db.pool())
                .await?;
        assert_eq!(before, after);
        let value: String = sqlx::query_scalar("SELECT label FROM fk_sources WHERE id='child'")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(value, "history");
        // Demonstrate the constraint semantics the ORM refused to reinterpret.
        if clause.contains("UPDATE CASCADE") {
            sqlx::query("UPDATE owned_notes SET id='moved' WHERE id='parent'")
                .execute(db.pool())
                .await?;
            let value: String = sqlx::query_scalar("SELECT parent_id FROM fk_sources")
                .fetch_one(db.pool())
                .await?;
            assert_eq!(value, "moved");
        } else if clause.contains("SET DEFAULT") {
            sqlx::query("DELETE FROM owned_notes WHERE id='parent'")
                .execute(db.pool())
                .await?;
            let value: String = sqlx::query_scalar("SELECT parent_id FROM fk_sources")
                .fetch_one(db.pool())
                .await?;
            assert_eq!(value, "fallback");
        } else if clause.contains("DEFERRED") {
            let mut tx = db.pool().begin().await?;
            sqlx::query("UPDATE fk_sources SET parent_id='later'")
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO owned_notes(id,label) VALUES('later','later')")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_apply_rechecks_reserved_incoming_fk_inside_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let manager = db.schema();
    let parent = target::<SqliteBackend>();
    let plan = manager
        .plan_owned_migration(
            "parent",
            "fixture",
            &parent,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    let mut upgraded = schema().schema().clone();
    let mut extra = upgraded.collections[0].fields[3].clone();
    extra.id = FieldId::new("extra")?;
    extra.api_name = "extra".into();
    extra.physical_column = "extra".into();
    upgraded.collections[0].fields.push(extra);
    let upgraded = upgraded
        .validate()?
        .physical_schema::<SqliteBackend>(RuntimeMigrationLimits::default())?;
    sqlx::query("CREATE TABLE unrelated_parent(id TEXT PRIMARY KEY)")
        .execute(db.pool())
        .await?;
    sqlx::query("CREATE TABLE unrelated_child(id TEXT PRIMARY KEY, parent_id TEXT REFERENCES unrelated_parent(id) ON DELETE SET DEFAULT DEFERRABLE INITIALLY DEFERRED)").execute(db.pool()).await?;
    // Unrelated unsupported FKs remain untouched, and cannot block an owned no-op.
    assert!(
        manager
            .plan_owned_migration(
                "unrelated",
                "bounded scope",
                &parent,
                &ownership(),
                PlanOptions::strict()
            )
            .await?
            .steps()
            .is_empty()
    );
    // Replan to bind the unrelated tables, which still belong to the full baseline.
    let plan = manager
        .plan_owned_migration(
            "upgrade",
            "add field",
            &upgraded,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    // Reserved sources are omitted from the legacy baseline hash. Only the
    // complete live capability check on the pinned apply connection can catch this.
    for clause in [
        "ON DELETE SET DEFAULT",
        "ON DELETE RESTRICT ON UPDATE CASCADE",
        "ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED",
    ] {
        sqlx::query(&format!("CREATE TABLE __graphql_orm_external_link(id TEXT PRIMARY KEY NOT NULL, parent_id TEXT DEFAULT 'fallback' REFERENCES owned_notes(id) {clause})")).execute(db.pool()).await?;
        rejected_fk(
            manager
                .apply_owned_migration(&plan, Default::default())
                .await
                .unwrap_err(),
            "__graphql_orm_external_link",
        );
        let columns: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pragma_table_info('owned_notes') WHERE name='extra'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(columns, 0);
        let history: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM __graphql_orm_migrations WHERE version='upgrade'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(history, 0);
        sqlx::query("DROP TABLE __graphql_orm_external_link")
            .execute(db.pool())
            .await?;
    }
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    assert!(
        manager
            .plan_owned_migration(
                "noop",
                "replan",
                &upgraded,
                &ownership(),
                PlanOptions::strict()
            )
            .await?
            .steps()
            .is_empty()
    );
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_owned_fk_semantics_and_reserved_apply_recheck()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("owned-fk-semantics")?;
    let db = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    let manager = db.schema();
    let parent = target::<PostgresBackend>();
    let plan = manager
        .plan_owned_migration(
            "parent",
            "fixture",
            &parent,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    let managed = ManagedTableSet::new(["owned_notes".into(), "fk_sources".into()])?;
    for clause in [
        "ON DELETE SET DEFAULT",
        "ON DELETE RESTRICT ON UPDATE CASCADE",
        "ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED",
        "ON DELETE NO ACTION",
    ] {
        sqlx::query(&format!("CREATE TABLE fk_sources(id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL DEFAULT 'fallback', label TEXT NOT NULL, FOREIGN KEY(parent_id) REFERENCES owned_notes(id) {clause})")).execute(db.pool()).await?;
        sqlx::query(
            "INSERT INTO owned_notes(id,label) VALUES('parent','parent'),('fallback','fallback')",
        )
        .execute(db.pool())
        .await?;
        sqlx::query(
            "INSERT INTO fk_sources(id,parent_id,label) VALUES('child','parent','history')",
        )
        .execute(db.pool())
        .await?;
        let before: String = sqlx::query_scalar("SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid='fk_sources'::regclass AND contype='f'").fetch_one(db.pool()).await?;
        rejected_fk(
            manager
                .plan_owned_migration(
                    "change",
                    "change label",
                    &fk_target(),
                    &managed,
                    PlanOptions::strict(),
                )
                .await
                .unwrap_err(),
            "fk_sources",
        );
        rejected_fk(
            manager
                .validate_owned_schema(&fk_target(), &managed)
                .await
                .unwrap_err(),
            "fk_sources",
        );
        rejected_fk(
            manager
                .runtime_mutation_environment(std::sync::Arc::new(schema()), &parent, &ownership())
                .await
                .unwrap_err(),
            "fk_sources",
        );
        let after: String = sqlx::query_scalar("SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid='fk_sources'::regclass AND contype='f'").fetch_one(db.pool()).await?;
        assert_eq!(before, after);
        // Demonstrate the constraint semantics the ORM refused to reinterpret.
        if clause.contains("UPDATE CASCADE") {
            sqlx::query("UPDATE owned_notes SET id='moved' WHERE id='parent'")
                .execute(db.pool())
                .await?;
            let value: String = sqlx::query_scalar("SELECT parent_id FROM fk_sources")
                .fetch_one(db.pool())
                .await?;
            assert_eq!(value, "moved");
        } else if clause.contains("SET DEFAULT") {
            sqlx::query("DELETE FROM owned_notes WHERE id='parent'")
                .execute(db.pool())
                .await?;
            let value: String = sqlx::query_scalar("SELECT parent_id FROM fk_sources")
                .fetch_one(db.pool())
                .await?;
            assert_eq!(value, "fallback");
        } else if clause.contains("DEFERRED") {
            let mut tx = db.pool().begin().await?;
            sqlx::query("UPDATE fk_sources SET parent_id='later'")
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO owned_notes(id,label) VALUES('later','later')")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        sqlx::query("DROP TABLE fk_sources")
            .execute(db.pool())
            .await?;
        sqlx::query("DELETE FROM owned_notes")
            .execute(db.pool())
            .await?;
    }
    let mut upgraded = schema().schema().clone();
    let mut extra = upgraded.collections[0].fields[3].clone();
    extra.id = FieldId::new("extra")?;
    extra.api_name = "extra".into();
    extra.physical_column = "extra".into();
    upgraded.collections[0].fields.push(extra);
    let upgraded = upgraded
        .validate()?
        .physical_schema::<PostgresBackend>(RuntimeMigrationLimits::default())?;
    let plan = manager
        .plan_owned_migration(
            "upgrade",
            "add field",
            &upgraded,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    for clause in [
        "ON DELETE SET DEFAULT",
        "ON DELETE RESTRICT ON UPDATE CASCADE",
        "ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED",
    ] {
        sqlx::query(&format!("CREATE TABLE __graphql_orm_external_link(id TEXT PRIMARY KEY NOT NULL, parent_id TEXT DEFAULT 'fallback' REFERENCES owned_notes(id) {clause})")).execute(db.pool()).await?;
        rejected_fk(
            manager
                .apply_owned_migration(&plan, Default::default())
                .await
                .unwrap_err(),
            "__graphql_orm_external_link",
        );
        let columns: i64 = sqlx::query_scalar("SELECT count(*) FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='owned_notes' AND column_name='extra'").fetch_one(db.pool()).await?;
        assert_eq!(columns, 0);
        let history: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM __graphql_orm_migrations WHERE version='upgrade'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(history, 0);
        sqlx::query("DROP TABLE __graphql_orm_external_link")
            .execute(db.pool())
            .await?;
    }
    // Cross-schema incoming sources are visible in pg_catalog and cannot be
    // certified by the schema-local canonical dependency model.
    sqlx::query("CREATE SCHEMA external_owner")
        .execute(db.pool())
        .await?;
    sqlx::query("CREATE TABLE external_owner.links(id TEXT PRIMARY KEY, parent_id TEXT REFERENCES owned_notes(id) ON DELETE RESTRICT)").execute(db.pool()).await?;
    rejected_fk(
        manager
            .runtime_mutation_environment(std::sync::Arc::new(schema()), &parent, &ownership())
            .await
            .unwrap_err(),
        "external_owner.links",
    );
    sqlx::query("DROP SCHEMA external_owner CASCADE")
        .execute(db.pool())
        .await?;
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_successful_owned_rebuild_retains_memory_database_and_enforcement()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    let manager = db.schema();
    let initial = target::<SqliteBackend>();
    let plan = manager
        .plan_owned_migration(
            "initial",
            "fixture",
            &initial,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    sqlx::query("INSERT INTO owned_notes(id,label) VALUES('retained','history')")
        .execute(db.pool())
        .await?;
    let mut definition = schema().schema().clone();
    definition.collections[0].fields[1].nullable = true;
    let updated = definition
        .validate()?
        .physical_schema::<SqliteBackend>(RuntimeMigrationLimits::default())?;
    let plan = manager
        .plan_owned_migration(
            "rebuild",
            "nullable label only",
            &updated,
            &ownership(),
            PlanOptions::strict(),
        )
        .await?;
    assert!(
        plan.statements()
            .iter()
            .any(|sql| sql.starts_with("PRAGMA foreign_keys = OFF"))
    );
    manager
        .apply_owned_migration(&plan, Default::default())
        .await?;
    let retained: (String, i64) =
        sqlx::query_as("SELECT label,score FROM owned_notes WHERE id='retained'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(retained, ("history".into(), 7));
    let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(enabled, 1);
    assert!(
        manager
            .plan_owned_migration(
                "noop",
                "runtime",
                &updated,
                &ownership(),
                PlanOptions::strict()
            )
            .await?
            .steps()
            .is_empty()
    );
    let mut static_target = SchemaModel::from_entities(&[Note::metadata()]);
    static_target.tables[0]
        .columns
        .iter_mut()
        .find(|field| field.name == "label")
        .unwrap()
        .nullable = true;
    assert!(
        manager
            .plan_schema_target(
                "noop-static",
                "static",
                &SchemaTarget {
                    schema: static_target,
                    rls: RlsSchemaModel { entities: vec![] },
                }
            )
            .await?
            .migration
            .steps
            .is_empty()
    );
    Ok(())
}

// Released repository-only timestamp modes must retain their Integer/default DDL
// when converted through A's canonical owned physical target.
#[derive(graphql_orm::RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    repository_entity(
        backend = "sqlite",
        table = "owned_clocks",
        plural = "OwnedClocks",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    all(feature = "postgres", not(feature = "sqlite")),
    repository_entity(
        backend = "postgres",
        table = "owned_clocks",
        plural = "OwnedClocks",
        default_sort = "id ASC"
    )
)]
struct OwnedClock {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[graphql_orm(timestamp = "host")]
    created_at: i64,
    #[graphql_orm(timestamp = "host", db_column = "updated_at", default = "0")]
    modified_ms: i64,
}

async fn owned_integer_timestamps_noop<B: RuntimeMigrationBackend + MigrationBackend>(
    database: &Database<B>,
) -> Result<(), Box<dyn std::error::Error>> {
    let static_target = SchemaModel::from_entities(&[OwnedClock::metadata()]);
    let schema = RuntimeSchema::from_static_entities(&[OwnedClock::metadata()])?.validate()?;
    let target = schema.physical_schema::<B>(RuntimeMigrationLimits::default())?;
    assert_eq!(target.stable_hash(), static_target.stable_hash());
    for column in target.tables()[0]
        .columns()
        .iter()
        .filter(|c| c.name != "id")
    {
        assert!(matches!(column.sql_type.as_str(), "INTEGER" | "BIGINT"));
        let original = static_target.tables[0]
            .columns
            .iter()
            .find(|c| c.name == column.name)
            .unwrap();
        assert_eq!(column.default, original.default);
    }
    assert!(
        target.tables()[0]
            .columns()
            .iter()
            .find(|c| c.name == "created_at")
            .unwrap()
            .default
            .is_some()
    );
    assert_eq!(
        target.tables()[0]
            .columns()
            .iter()
            .find(|c| c.name == "updated_at")
            .unwrap()
            .default
            .as_deref(),
        Some("0")
    );
    let ownership = ManagedTableSet::new(["owned_clocks".to_owned()])?;
    let manager = database.schema();
    let plan = manager.plan_migration(
        "owned-clocks-v1",
        "static Integer defaults",
        &SchemaModel::from_entities(&[]),
        &static_target,
    )?;
    manager
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    let owned = manager
        .plan_owned_migration(
            "owned-clocks-v2",
            "same owned Integer defaults",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(owned.steps().is_empty());
    assert!(owned.statements().is_empty());
    let environment = manager
        .runtime_mutation_environment(std::sync::Arc::new(schema), &target, &ownership)
        .await?;
    assert_eq!(
        environment.schema().schema().collections[0].id.as_str(),
        "owned_clocks"
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_released_host_integer_timestamps_owned_noop()
-> Result<(), Box<dyn std::error::Error>> {
    let database = sqlite().await;
    owned_integer_timestamps_noop(&database).await?;
    database.pool().close().await;
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_released_host_integer_timestamps_owned_noop()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("owned-integer-timestamps")?;
    let database = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    owned_integer_timestamps_noop(&database).await?;
    database.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

async fn datetime_fixed_point<B: RuntimeMigrationBackend>(
    database: &Database<B>,
) -> Result<(), Box<dyn std::error::Error>> {
    for (table, matrix, mixed) in [
        ("minimal_dates", false, false),
        ("matrix_dates", true, false),
        ("composed_dates", true, true),
    ] {
        let mut definition = schema().schema().clone();
        let collection = &mut definition.collections[0];
        collection.physical_table = table.into();
        collection.fields.truncate(1);
        collection.indexes.clear();
        for (name, nullable, default) in [
            ("required_date", false, None),
            ("nullable_date", true, None),
            (
                "required_now",
                false,
                Some(RuntimeDefault::CurrentTimestamp),
            ),
            ("nullable_now", true, Some(RuntimeDefault::CurrentTimestamp)),
        ]
        .into_iter()
        .take(if matrix { 4 } else { 1 })
        {
            collection.fields.push(RuntimeField {
                description: None,
                classification: None,
                export: None,
                id: FieldId::new(name)?,
                api_name: name.into(),
                physical_column: name.into(),
                value_kind: RuntimeValueKind::DateTime,
                nullable,
                unique: false,
                filterable: false,
                sortable: false,
                generated: false,
                default,
                format: None,
                auto_timestamp: None,
                auto_actor: None,
            });
        }
        let schema = std::sync::Arc::new(definition.validate()?);
        let mut target = schema.physical_schema::<B>(Default::default())?;
        let mut tables = vec![table.to_owned()];
        if mixed {
            target = target.with_static_entities(&[OwnedClock::metadata()])?;
            tables.push("owned_clocks".into());
        }
        let ownership = ManagedTableSet::new(tables)?;
        let manager = database.schema();
        let plan = manager
            .plan_owned_migration(
                table,
                "datetime fixed point",
                &target,
                &ownership,
                PlanOptions::strict(),
            )
            .await?;
        manager
            .apply_owned_migration(&plan, ApplyOptions::default())
            .await?;
        let noop = manager
            .plan_owned_migration(
                table,
                "unchanged datetime target",
                &target,
                &ownership,
                PlanOptions::strict(),
            )
            .await?;
        assert!(noop.steps().is_empty(), "{noop:?}");
        assert!(noop.statements().is_empty());
        manager
            .runtime_mutation_environment(schema, &target, &ownership)
            .await?;
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_datetime_required_nullable_defaults_and_composition_fixed_point()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    datetime_fixed_point(&db).await?;
    db.pool().close().await;
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_datetime_required_nullable_defaults_and_composition_fixed_point()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("datetime-fixed-point")?;
    let db = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    datetime_fixed_point(&db).await?;
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

// Exercise the same canonical diff for runtime ownership and the legacy static
// adapter; raw default/hash identities must not be rewritten to obtain a no-op.
async fn owned_string_defaults_fixed_point<B: RuntimeMigrationBackend>(
    database: &Database<B>,
) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
    let mut values = Vec::new();
    for (position, literal) in [
        "",
        "plain",
        "O'Reilly",
        "雪🦀",
        "x::text",
        "('x')::text",
        "path\\file",
        "quote'\\tail",
        "line\n\tend",
    ]
    .into_iter()
    .enumerate()
    {
        let table = format!("literal_defaults_{position}");
        let mut definition = schema().schema().clone();
        let collection = &mut definition.collections[0];
        collection.physical_table = table.clone();
        collection.fields.truncate(1);
        collection.indexes.clear();
        collection.fields.push(RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: FieldId::new("value")?,
            api_name: "value".into(),
            physical_column: "value".into(),
            value_kind: RuntimeValueKind::String,
            nullable: false,
            unique: position == 1,
            filterable: false,
            sortable: false,
            generated: false,
            default: Some(RuntimeDefault::Literal(literal.into())),
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        });
        if position == 2 {
            collection.indexes.push(RuntimeIndex {
                id: IndexId::new("literal_index")?,
                name: "idx_literal_value".into(),
                fields: vec![FieldId::new("value")?],
                unique: false,
            });
        }
        if position == 3 {
            collection.composite_unique.push(vec![
                collection.fields[0].id.clone(),
                FieldId::new("value")?,
            ]);
        }
        let runtime = std::sync::Arc::new(definition.validate()?);
        let target = runtime.physical_schema::<B>(Default::default())?;
        let hash = target.stable_hash();
        let ownership = ManagedTableSet::new([table.clone()])?;
        let manager = database.schema();
        let plan = manager
            .plan_owned_migration(
                &table,
                "string literal",
                &target,
                &ownership,
                PlanOptions::strict(),
            )
            .await?;
        manager
            .apply_owned_migration(
                &plan,
                ApplyOptions {
                    additive_only: true,
                    expected_current_schema_hash: Some(plan.source_schema_hash().into()),
                    ..Default::default()
                },
            )
            .await?;
        let noop = manager
            .plan_owned_migration(
                &table,
                "same literal",
                &target,
                &ownership,
                PlanOptions::strict(),
            )
            .await?;
        assert!(
            noop.steps().is_empty(),
            "string-default-roundtrip-unexpected-alter:{literal:?}: {noop:?}"
        );
        assert!(noop.statements().is_empty());
        assert!(
            manager
                .apply_owned_migration(&noop, Default::default())
                .await?
                .already_applied
        );
        manager
            .runtime_mutation_environment(runtime.clone(), &target, &ownership)
            .await?;
        assert_eq!(target.stable_hash(), hash);

        let mut changed = runtime.schema().clone();
        changed.collections[0].fields[1].default =
            Some(RuntimeDefault::Literal(format!("{literal}!")));
        let changed = std::sync::Arc::new(changed.validate()?);
        let changed_target = changed.physical_schema::<B>(Default::default())?;
        let difference = manager
            .plan_owned_migration(
                format!("{table}_different"),
                "different literal",
                &changed_target,
                &ownership,
                PlanOptions::strict(),
            )
            .await?;
        assert!(
            !difference.steps().is_empty(),
            "different literal must not compare equal"
        );
        rejected(
            manager
                .runtime_mutation_environment(changed, &changed_target, &ownership)
                .await
                .unwrap_err(),
            RuntimeMigrationDiagnosticCode::BaselineMismatch,
        );
        let unchanged = manager
            .plan_owned_migration(
                &table,
                "still unchanged",
                &target,
                &ownership,
                PlanOptions::strict(),
            )
            .await?;
        assert_eq!(unchanged.source_schema_hash(), noop.source_schema_hash());
        assert_eq!(target.stable_hash(), hash);
        values.push((table, literal.into()));
    }
    Ok(values)
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_string_literal_defaults_round_trip_exact_values()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    for (table, expected) in owned_string_defaults_fixed_point(&db).await? {
        sqlx::query(&format!("INSERT INTO {table}(id) VALUES ('stored')"))
            .execute(db.pool())
            .await?;
        let stored: String =
            sqlx::query_scalar(&format!("SELECT value FROM {table} WHERE id='stored'"))
                .fetch_one(db.pool())
                .await?;
        assert_eq!(stored, expected, "{table}");
    }
    db.pool().close().await;
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_owned_string_literal_defaults_round_trip_exact_values()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("string-defaults")?;
    let db = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    // Runtime literal rendering follows PostgreSQL's standard SQL string mode.
    let standard: String = sqlx::query_scalar("SHOW standard_conforming_strings")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(standard, "on");
    for (table, expected) in owned_string_defaults_fixed_point(&db).await? {
        sqlx::query(&format!("INSERT INTO {table}(id) VALUES ('stored')"))
            .execute(db.pool())
            .await?;
        let stored: String =
            sqlx::query_scalar(&format!("SELECT value FROM {table} WHERE id='stored'"))
                .fetch_one(db.pool())
                .await?;
        assert_eq!(stored, expected, "{table}");
    }
    let live = PostgresBackend::introspect_owned(db.pool()).await?;
    let ownership = ManagedTableSet::new((0..9).map(|i| format!("literal_defaults_{i}")))?;
    let manager = db.schema();
    let stale = manager
        .plan_owned_migration(
            "stale-literal",
            "guard literal drift",
            &live,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(stale.steps().is_empty());
    let history_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM __graphql_orm_migrations")
        .fetch_one(db.pool())
        .await?;
    sqlx::query(
        "ALTER TABLE literal_defaults_1 ALTER COLUMN value SET DEFAULT 'actually different'",
    )
    .execute(db.pool())
    .await?;
    rejected(
        manager
            .apply_owned_migration(
                &stale,
                ApplyOptions {
                    expected_current_schema_hash: Some(stale.source_schema_hash().into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::BaselineMismatch,
    );
    let history_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM __graphql_orm_migrations")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(history_before, history_after);
    let changed = manager
        .plan_owned_migration(
            "different-live-literal",
            "real drift remains visible",
            &live,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert!(!changed.steps().is_empty());
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[tokio::test]
async fn postgres_owned_real_text_defaults_apply_certify_and_rollback_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    let mut owned = owned_postgres::OwnedPostgres::start("owned-default-alter")?;
    let db = Database::<PostgresBackend>::connect_postgres(&owned.url).await?;
    let manager = db.schema();
    let managed = ownership();
    let make_schema = |value: Option<&str>| {
        let mut raw = schema().schema().clone();
        raw.collections[0]
            .fields
            .iter_mut()
            .find(|f| f.physical_column == "label")
            .unwrap()
            .default = value.map(|value| RuntimeDefault::Literal(value.into()));
        raw.validate().unwrap()
    };
    let initial_schema = make_schema(None);
    let initial_target = initial_schema.physical_schema::<PostgresBackend>(Default::default())?;
    let initial = manager
        .plan_owned_migration(
            "default-initial",
            "create",
            &initial_target,
            &managed,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&initial, Default::default())
        .await?;
    sqlx::query("INSERT INTO owned_notes(id,label) VALUES ('existing','preserved')")
        .execute(db.pool())
        .await?;
    let mut last_hash = initial.plan_hash().to_owned();
    let mut last_target_hash = initial.target_schema_hash().to_owned();
    for (index, value) in [Some("old"), Some("O'Brien 雪"), None]
        .into_iter()
        .enumerate()
    {
        let runtime = make_schema(value);
        let target = runtime.physical_schema::<PostgresBackend>(Default::default())?;
        let version = format!("default-{index}");
        let plan = manager
            .plan_owned_migration(
                &version,
                "change default",
                &target,
                &managed,
                PlanOptions::strict(),
            )
            .await?;
        assert!(!plan.steps().is_empty());
        assert_ne!(plan.plan_hash(), last_hash);
        last_hash = plan.plan_hash().to_owned();
        assert_ne!(plan.target_schema_hash(), last_target_hash);
        last_target_hash = plan.target_schema_hash().to_owned();
        assert!(
            plan.statements()
                .iter()
                .any(|s| s.contains(if value.is_some() {
                    "SET DEFAULT"
                } else {
                    "DROP DEFAULT"
                }))
        );
        manager
            .apply_owned_migration(&plan, Default::default())
            .await?;
        let id = format!("insert-{index}");
        if let Some(expected) = value {
            let actual: String =
                sqlx::query_scalar("INSERT INTO owned_notes(id) VALUES ($1) RETURNING label")
                    .bind(&id)
                    .fetch_one(db.pool())
                    .await?;
            assert_eq!(actual, expected);
        } else {
            let error = sqlx::query("INSERT INTO owned_notes(id) VALUES ($1)")
                .bind(&id)
                .execute(db.pool())
                .await
                .unwrap_err();
            assert_eq!(
                error.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("23502")
            );
            let default: Option<String> = sqlx::query_scalar("SELECT column_default FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='owned_notes' AND column_name='label'")
                .fetch_one(db.pool()).await?;
            assert!(default.is_none());
        }
        let preserved: String =
            sqlx::query_scalar("SELECT label FROM owned_notes WHERE id='existing'")
                .fetch_one(db.pool())
                .await?;
        assert_eq!(preserved, "preserved");
        let recorded: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version=$1")
                .bind(&version)
                .fetch_one(db.pool())
                .await?;
        assert_eq!(recorded, 1);
        let no_op = manager
            .plan_owned_migration(&version, "replan", &target, &managed, PlanOptions::strict())
            .await?;
        assert!(no_op.steps().is_empty(), "{no_op:?}");
        assert!(no_op.statements().is_empty());
        assert!(
            manager
                .apply_owned_migration(&no_op, Default::default())
                .await?
                .already_applied
        );
        manager
            .runtime_mutation_environment(std::sync::Arc::new(runtime), &target, &managed)
            .await?;
    }
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT id,label FROM owned_notes ORDER BY id")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        [
            ("existing".into(), "preserved".into()),
            ("insert-0".into(), "old".into()),
            ("insert-1".into(), "O'Brien 雪".into())
        ]
    );
    let rows_before: Vec<(String, String, i64, Option<String>)> =
        sqlx::query_as("SELECT id,label,score,optional FROM owned_notes ORDER BY id")
            .fetch_all(db.pool())
            .await?;
    let history_before: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(h)::text FROM __graphql_orm_migrations h ORDER BY version",
    )
    .fetch_all(db.pool())
    .await?;
    // A later failing nullability alteration must roll back the earlier SET
    // DEFAULT and must not record a successful version.
    let mut invalid = make_schema(Some("must roll back")).schema().clone();
    invalid.collections[0]
        .fields
        .iter_mut()
        .find(|f| f.physical_column == "optional")
        .unwrap()
        .nullable = false;
    let invalid = invalid
        .validate()
        .unwrap()
        .physical_schema::<PostgresBackend>(Default::default())?;
    let plan = manager
        .plan_owned_migration(
            "default-rollback",
            "fail after default",
            &invalid,
            &managed,
            PlanOptions::strict(),
        )
        .await?;
    let default_position = plan
        .statements()
        .iter()
        .position(|s| s.contains("label SET DEFAULT"))
        .unwrap();
    let failing_position = plan
        .statements()
        .iter()
        .position(|s| s.contains("optional SET NOT NULL"))
        .unwrap();
    assert!(default_position < failing_position);
    let error = manager
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    match error {
        RuntimeMigrationError::Database(error) => assert_eq!(
            error.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("23502")
        ),
        other => panic!("expected PostgreSQL NOT NULL failure, got {other:?}"),
    }
    let default: Option<String> = sqlx::query_scalar("SELECT column_default FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='owned_notes' AND column_name='label'").fetch_one(db.pool()).await?;
    assert!(default.is_none());
    let recorded: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version='default-rollback'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(recorded, 0);
    let after: Vec<(String, String, i64, Option<String>)> =
        sqlx::query_as("SELECT id,label,score,optional FROM owned_notes ORDER BY id")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(after, rows_before);
    let history_after: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(h)::text FROM __graphql_orm_migrations h ORDER BY version",
    )
    .fetch_all(db.pool())
    .await?;
    assert_eq!(history_after, history_before);
    let history_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM __graphql_orm_migrations")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(history_count, 4);
    db.pool().close().await;
    owned.cleanup()?;
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_column_drop_preserves_unrelated_index_and_incoming_key()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    sqlx::raw_sql(
        "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL, label TEXT NOT NULL, retired_payload TEXT);
         CREATE INDEX parent_label ON parent(label);
         CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id TEXT
             REFERENCES parent(id) ON DELETE RESTRICT);
         INSERT INTO parent (rowid, id, label, retired_payload)
             VALUES (-7, 'a', 'retained', 'retired'), (91, 'b', 'also retained', NULL);
         INSERT INTO child VALUES (11, 'a'), (16, 'b');",
    )
    .execute(db.pool())
    .await?;
    let mut expected = introspect_sqlite_schema(&db).await?;
    expected
        .tables
        .iter_mut()
        .find(|table| table.table_name == "parent")
        .unwrap()
        .columns
        .retain(|column| column.name != "retired_payload");
    let ownership = ManagedTableSet::new(["parent".into(), "child".into()])?;
    let manager = db.schema();
    let plan = manager
        .plan_owned_migration(
            "drop-retired",
            "drop retired payload",
            &OwnedSchemaModel::from(&expected),
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    assert_eq!(plan.steps().len(), 1);
    assert_eq!(plan.steps()[0].risk(), MigrationRisk::Destructive);
    assert!(
        manager
            .apply_owned_migration(&plan, Default::default())
            .await
            .is_err()
    );
    manager
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(introspect_sqlite_schema(&db).await?, expected);
    assert_eq!(
        sqlx::query_as::<_, (i64, String, String)>(
            "SELECT rowid, id, label FROM parent ORDER BY rowid"
        )
        .fetch_all(db.pool())
        .await?,
        [
            (-7, "a".into(), "retained".into()),
            (91, "b".into(), "also retained".into())
        ],
    );
    assert_eq!(
        sqlx::query_as::<_, (i64, String)>("SELECT id, parent_id FROM child ORDER BY id")
            .fetch_all(db.pool())
            .await?,
        [(11, "a".into()), (16, "b".into())],
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_column_drop_preserves_physical_options_and_host_objects()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    sqlx::raw_sql(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY, label TEXT NOT NULL, retired_payload TEXT)
             STRICT, WITHOUT ROWID;
         CREATE INDEX parent_label ON parent(label COLLATE NOCASE DESC)
             WHERE length(label) > 0;
         CREATE TABLE child (
             id INTEGER PRIMARY KEY,
             parent_id INTEGER REFERENCES parent(id) ON UPDATE CASCADE
                 ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED
         );
         CREATE TABLE audit (label TEXT);
         CREATE TRIGGER capture_label AFTER UPDATE OF label ON parent
             BEGIN INSERT INTO audit VALUES (NEW.label); END;
         CREATE VIEW labels AS SELECT label FROM parent;
         CREATE TABLE __graphql_orm_migrations (
             version TEXT PRIMARY KEY, description TEXT NOT NULL,
             applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, backend TEXT,
             graphql_orm_version TEXT, source_schema_hash TEXT, target_schema_hash TEXT,
             plan_hash TEXT, policy TEXT
         );
         INSERT INTO parent VALUES (7, 'retained', 'retired'), (14, 'also retained', NULL);
         INSERT INTO child VALUES (11, 7), (16, 14);",
    )
    .execute(db.pool())
    .await?;
    let catalog = "SELECT rowid, type, name, tbl_name, rootpage, sql
                   FROM main.sqlite_schema ORDER BY rowid";
    type CatalogRow = (i64, String, String, String, i64, Option<String>);
    let mut expected_catalog: Vec<CatalogRow> =
        sqlx::query_as(catalog).fetch_all(db.pool()).await?;
    expected_catalog
        .iter_mut()
        .find(|row| row.2 == "parent")
        .unwrap()
        .5 = Some(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY, label TEXT NOT NULL)
             STRICT, WITHOUT ROWID"
            .into(),
    );
    let mut expected = introspect_sqlite_schema(&db).await?;
    let mut wanted = expected.clone();
    wanted.tables.retain(|table| table.table_name == "parent");
    wanted.tables[0]
        .columns
        .retain(|column| column.name != "retired_payload");
    expected
        .tables
        .iter_mut()
        .find(|table| table.table_name == "parent")
        .unwrap()
        .columns
        .retain(|column| column.name != "retired_payload");

    let manager = db.schema();
    let plan = manager
        .plan_owned_migration(
            "drop-retired",
            "drop retired payload",
            &OwnedSchemaModel::from(&wanted),
            &ManagedTableSet::new(["parent".into()])?,
            PlanOptions::strict(),
        )
        .await?;
    assert_eq!(
        plan.statements(),
        [r#"ALTER TABLE main."parent" DROP COLUMN "retired_payload""#]
    );
    manager
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;

    let after: Vec<CatalogRow> = sqlx::query_as(catalog).fetch_all(db.pool()).await?;
    assert_eq!(after, expected_catalog);
    assert_eq!(introspect_sqlite_schema(&db).await?, expected);
    assert_eq!(
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT wr, strict FROM pragma_table_list WHERE schema='main' AND name='parent'",
        )
        .fetch_one(db.pool())
        .await?,
        (1, 1),
    );
    assert_eq!(
        sqlx::query_as::<_, (i64, String)>("SELECT id, label FROM parent ORDER BY id")
            .fetch_all(db.pool())
            .await?,
        [(7, "retained".into()), (14, "also retained".into())],
    );
    assert_eq!(
        sqlx::query_as::<_, (i64, i64)>("SELECT id, parent_id FROM child ORDER BY id")
            .fetch_all(db.pool())
            .await?,
        [(11, 7), (16, 14)],
    );
    let mut tx = db.pool().begin().await?;
    sqlx::query("INSERT INTO child VALUES (12, 9)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE parent SET id=9, label='changed' WHERE id=7")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT parent_id FROM child WHERE id=11")
            .fetch_one(db.pool())
            .await?,
        9,
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT label FROM audit")
            .fetch_one(db.pool())
            .await?,
        "changed",
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_multi_column_drop_keeps_rebuild_refusal()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    sqlx::raw_sql(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY, label TEXT, retired_a TEXT, retired_b TEXT);
         CREATE INDEX parent_label ON parent(label);
         INSERT INTO parent VALUES (7, 'retained', 'first', 'second');",
    )
    .execute(db.pool())
    .await?;
    let before = introspect_sqlite_schema(&db).await?;
    let mut target = before.clone();
    target.tables[0]
        .columns
        .retain(|column| !column.name.starts_with("retired_"));
    let manager = db.schema();
    let plan = manager
        .plan_owned_migration(
            "drop-two",
            "drop two retired columns",
            &OwnedSchemaModel::from(&target),
            &ManagedTableSet::new(["parent".into()])?,
            PlanOptions::strict(),
        )
        .await?;
    assert_eq!(plan.steps().len(), 2);
    assert!(
        plan.statements()
            .iter()
            .any(|statement| statement.starts_with("SELECT graphql_orm_rebuild_table(")),
        "{:?}",
        plan.statements()
    );
    let error = manager
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, RuntimeMigrationError::Database(sqlx::Error::Protocol(message))
            if message.contains("SQLite live rebuild cannot preserve this physical schema")),
        "{error:?}"
    );
    assert_eq!(introspect_sqlite_schema(&db).await?, before);
    assert_eq!(
        sqlx::query_as::<_, (String, String)>("SELECT retired_a, retired_b FROM parent")
            .fetch_one(db.pool())
            .await?,
        ("first".into(), "second".into())
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_column_drop_preflights_live_dependencies_and_rolls_back()
-> Result<(), Box<dyn std::error::Error>> {
    let db = sqlite().await;
    sqlx::raw_sql(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY, label TEXT, retired_payload TEXT);
         INSERT INTO parent VALUES (7, 'retained', 'retired');",
    )
    .execute(db.pool())
    .await?;
    let before = introspect_sqlite_schema(&db).await?;
    let mut target = before.clone();
    target.tables[0]
        .columns
        .retain(|column| column.name != "retired_payload");
    let manager = db.schema();
    let ownership = ManagedTableSet::new(["parent".into()])?;
    let target = OwnedSchemaModel::from(&target);
    let options = ApplyOptions {
        allow_destructive: true,
        ..Default::default()
    };
    let plan = manager
        .plan_owned_migration(
            "drop-retired",
            "drop retired payload",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    // Views are absent from the modeled baseline. The dependency check must use
    // the catalog under the transaction's write reservation.
    sqlx::query("CREATE VIEW retained_view AS SELECT retired_payload FROM parent")
        .execute(db.pool())
        .await?;
    let error = manager
        .plan_owned_migration(
            "drop-retired",
            "drop retired payload",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await
        .unwrap_err();
    let RuntimeMigrationError::Diagnostics(diagnostics) = error else {
        panic!("expected a plan-time dependency diagnostic, got {error:?}");
    };
    assert_eq!(
        diagnostics.0[0].code,
        RuntimeMigrationDiagnosticCode::InvalidPhysicalContract
    );
    assert!(
        diagnostics.0[0]
            .subject
            .as_deref()
            .is_some_and(|subject| subject.contains("retained_view")),
        "{diagnostics:?}"
    );
    let error = manager
        .apply_owned_migration(&plan, options.clone())
        .await
        .unwrap_err();
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .to_string()
            .contains("view retained_view"),
        "{error:?}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM main.sqlite_schema WHERE name='__graphql_orm_migrations'",
        )
        .fetch_one(db.pool())
        .await?,
        0,
    );

    sqlx::raw_sql(
        "DROP VIEW retained_view;
         CREATE TABLE __graphql_orm_migrations (
             version TEXT PRIMARY KEY, description TEXT NOT NULL,
             applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
         );
         CREATE TRIGGER fail_history_insert BEFORE INSERT ON __graphql_orm_migrations
         BEGIN SELECT RAISE(ABORT, 'history insert after drop'); END;",
    )
    .execute(db.pool())
    .await?;
    let catalog = "SELECT name, sql FROM main.sqlite_schema ORDER BY name";
    let schema_before: Vec<(String, Option<String>)> =
        sqlx::query_as(catalog).fetch_all(db.pool()).await?;
    let error = manager
        .apply_owned_migration(&plan, options)
        .await
        .unwrap_err();
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .to_string()
            .contains("history insert after drop"),
        "{error:?}"
    );
    let schema_after: Vec<(String, Option<String>)> =
        sqlx::query_as(catalog).fetch_all(db.pool()).await?;
    assert_eq!(schema_after, schema_before);
    assert_eq!(introspect_sqlite_schema(&db).await?, before);
    assert_eq!(
        sqlx::query_as::<_, (i64, String, String)>("SELECT id, label, retired_payload FROM parent")
            .fetch_one(db.pool())
            .await?,
        (7, "retained".into(), "retired".into()),
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM __graphql_orm_migrations")
            .fetch_one(db.pool())
            .await?,
        0,
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_text_primary_key_tightening_preserves_incoming_cascade()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-tighten-{}.sqlite",
        graphql_orm::uuid::Uuid::new_v4()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let pool = sqlx::sqlite::SqlitePoolOptions::new().connect(&url).await?;
    let db = Database::<SqliteBackend>::new(pool);
    sqlx::raw_sql(
        "CREATE TABLE parent (\"id\" TEXT PRIMARY KEY, active INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE child (parent_id TEXT NOT NULL REFERENCES parent(id) ON DELETE CASCADE);
         CREATE INDEX original_parent_active ON parent (active DESC);
         INSERT INTO parent (rowid, id) VALUES (42, 'kept');
         INSERT INTO child VALUES ('kept');
         CREATE TABLE __graphql_orm_migrations (
             version TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
             description TEXT NOT NULL
         );
         INSERT INTO __graphql_orm_migrations (version, description) VALUES ('prior', 'prior plan');",
    )
    .execute(db.pool())
    .await?;
    let (target, ownership) = sqlite_text_primary_key_target(&db).await?;
    let manager = db.schema();
    rejected(
        manager
            .plan_owned_migration(
                "tighten-key",
                "require a parent key",
                &target,
                &ownership,
                PlanOptions::managed_tables_only(),
            )
            .await
            .unwrap_err(),
        RuntimeMigrationDiagnosticCode::UnmanagedDependency,
    );
    let plan = manager
        .plan_owned_sqlite_text_primary_key_tightening(
            "tighten-key",
            "require a parent key",
            &target,
            &ownership,
            PlanOptions::managed_tables_only(),
            "parent",
        )
        .await?;
    manager
        .apply_owned_migration(&plan, ApplyOptions::default())
        .await?;
    assert_eq!(
        sqlx::query_as::<_, (i64, String, i64)>("SELECT rowid, id, active FROM parent")
            .fetch_one(db.pool())
            .await?,
        (42, "kept".into(), 0),
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT parent_id FROM child")
            .fetch_all(db.pool())
            .await?,
        ["kept"],
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sql FROM main.sqlite_schema WHERE name='original_parent_active'",
        )
        .fetch_one(db.pool())
        .await?,
        "CREATE INDEX original_parent_active ON parent (active DESC)",
    );
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name='added_parent_id' AND tbl_name='parent')",
    ).fetch_one(db.pool()).await?);
    assert_eq!(
        sqlx::query_as::<_, (String, String)>(
            "SELECT version, description FROM __graphql_orm_migrations ORDER BY version",
        )
        .fetch_all(db.pool())
        .await?,
        [
            ("prior".into(), "prior plan".into()),
            ("tighten-key".into(), "require a parent key".into()),
        ],
    );
    sqlx::query("INSERT INTO independent VALUES ('new', 1)")
        .execute(db.pool())
        .await?;
    db.pool().close().await;

    let db = Database::<SqliteBackend>::connect_sqlite(&url).await?;
    let manager = db.schema();
    let restart = manager
        .plan_owned_sqlite_text_primary_key_tightening(
            "tighten-key",
            "require a parent key",
            &target,
            &ownership,
            PlanOptions::managed_tables_only(),
            "parent",
        )
        .await?;
    assert!(restart.steps().is_empty(), "{:?}", restart.steps());
    assert_eq!(
        sqlx::query_as::<_, (i64, String, i64)>("SELECT rowid, id, active FROM parent")
            .fetch_one(db.pool())
            .await?,
        (42, "kept".into(), 0),
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT parent_id FROM child")
            .fetch_all(db.pool())
            .await?,
        ["kept"],
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sql FROM main.sqlite_schema WHERE name='original_parent_active'",
        )
        .fetch_one(db.pool())
        .await?,
        "CREATE INDEX original_parent_active ON parent (active DESC)",
    );
    assert!(
        manager
            .apply_owned_migration(&restart, ApplyOptions::default())
            .await?
            .already_applied
    );
    assert!(
        sqlx::query("INSERT INTO parent(id) VALUES ('missing active')")
            .execute(db.pool())
            .await
            .is_err()
    );
    assert!(
        sqlx::query("INSERT INTO parent VALUES (NULL, 0)")
            .execute(db.pool())
            .await
            .is_err()
    );
    assert!(
        sqlx::query("INSERT INTO child VALUES ('missing parent')")
            .execute(db.pool())
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM parent WHERE id='kept'")
        .execute(db.pool())
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM child")
            .fetch_one(db.pool())
            .await?,
        0
    );
    db.pool().close().await;
    std::fs::remove_file(path)?;
    Ok(())
}

#[cfg(feature = "sqlite")]
async fn sqlite_text_primary_key_target(
    db: &Database<SqliteBackend>,
) -> Result<(OwnedSchemaModel, ManagedTableSet), Box<dyn std::error::Error>> {
    let mut target = introspect_sqlite_schema(db).await?;
    target.tables.retain(|table| table.table_name == "parent");
    let parent = &mut target.tables[0];
    parent.columns[0].nullable = false;
    parent.columns[1].default = None;
    parent
        .indexes
        .push(IndexDef::new("added_parent_id", &["id"]));
    let mut independent = parent.clone();
    independent.table_name = "independent".into();
    independent.indexes.clear();
    target.tables.push(independent);
    let target = OwnedSchemaModel::from(&target);
    let ownership = ManagedTableSet::new(["parent".into(), "independent".into()])?;
    Ok((target, ownership))
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_text_primary_key_tightening_refuses_and_rolls_back()
-> Result<(), Box<dyn std::error::Error>> {
    for (key, extra, expected) in [
        (
            "id TEXT PRIMARY KEY",
            "INSERT INTO parent VALUES (NULL, 9)",
            "existing rows have null keys",
        ),
        (
            "id TEXT PRIMARY KEY DESC",
            "SELECT 1",
            "SQLite live rebuild cannot preserve",
        ),
        (
            "id TEXT PRIMARY KEY",
            "CREATE INDEX added_parent_id ON child(parent_id)",
            "index added_parent_id already exists",
        ),
        (
            "id TEXT PRIMARY KEY",
            "CREATE TABLE __graphql_orm_migrations (version TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TRIGGER history_mutation AFTER INSERT ON __graphql_orm_migrations
             BEGIN DELETE FROM parent; END;",
            "SQLite live rebuild cannot preserve",
        ),
    ] {
        let db = sqlite().await;
        sqlx::raw_sql(&format!(
            "CREATE TABLE parent ({key}, active INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE child (parent_id TEXT NOT NULL REFERENCES parent(id) ON DELETE CASCADE);
             CREATE INDEX original_parent_active ON parent (active DESC);
             INSERT INTO parent VALUES ('kept', 7);
             INSERT INTO child VALUES ('kept');"
        ))
        .execute(db.pool())
        .await?;
        let (target, ownership) = sqlite_text_primary_key_target(&db).await?;
        let manager = db.schema();
        let null_case = expected == "existing rows have null keys";
        if !null_case {
            sqlx::raw_sql(extra).execute(db.pool()).await?;
        }
        let plan = manager
            .plan_owned_sqlite_text_primary_key_tightening(
                "tighten-key",
                "require a parent key",
                &target,
                &ownership,
                PlanOptions::managed_tables_only(),
                "parent",
            )
            .await?;
        if null_case {
            assert!(
                manager
                    .apply_owned_migration(
                        &plan,
                        ApplyOptions {
                            additive_only: true,
                            ..Default::default()
                        }
                    )
                    .await
                    .is_err()
            );
            sqlx::raw_sql(extra).execute(db.pool()).await?;
        }
        let catalog_sql = "SELECT name, sql FROM main.sqlite_schema ORDER BY type, name";
        let parent_sql = "SELECT rowid, id, active FROM parent ORDER BY rowid";
        type Catalog = Vec<(String, Option<String>)>;
        type ParentRows = Vec<(i64, Option<String>, i64)>;
        let catalog: Catalog = sqlx::query_as(catalog_sql).fetch_all(db.pool()).await?;
        let rows: ParentRows = sqlx::query_as(parent_sql).fetch_all(db.pool()).await?;

        let error = manager
            .apply_owned_migration(&plan, ApplyOptions::default())
            .await
            .unwrap_err();
        assert!(
            matches!(&error, RuntimeMigrationError::Database(source) if source.to_string().contains(expected)),
            "{error:?}"
        );
        assert_eq!(
            sqlx::query_as::<_, (String, Option<String>)>(catalog_sql)
                .fetch_all(db.pool())
                .await?,
            catalog
        );
        assert_eq!(
            sqlx::query_as::<_, (i64, Option<String>, i64)>(parent_sql)
                .fetch_all(db.pool())
                .await?,
            rows
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT parent_id FROM child")
                .fetch_all(db.pool())
                .await?,
            ["kept"]
        );
        assert!(
            sqlx::query("INSERT INTO child VALUES ('missing parent')")
                .execute(db.pool())
                .await
                .is_err()
        );
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_text_key_review_refuses_history_conflict_policies()
-> Result<(), Box<dyn std::error::Error>> {
    for conflict in ["REPLACE", "IGNORE"] {
        let db = sqlite().await;
        sqlx::raw_sql(&format!(
            "CREATE TABLE __graphql_orm_migrations (
                version TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                description TEXT NOT NULL UNIQUE ON CONFLICT {conflict}
             );
             INSERT INTO __graphql_orm_migrations VALUES ('prior', 'prior-time', 'require a parent key');"
        ))
        .execute(db.pool())
        .await?;
        assert_sqlite_text_key_review_refusal(&db, "SQLite live rebuild cannot preserve").await?;
        assert_eq!(
            sqlx::query_as::<_, (String, String, String)>(
                "SELECT version, applied_at, description FROM __graphql_orm_migrations",
            )
            .fetch_all(db.pool())
            .await?,
            [(
                "prior".into(),
                "prior-time".into(),
                "require a parent key".into()
            )],
            "{conflict}",
        );
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_text_key_review_refuses_raw_memory_pool() -> Result<(), Box<dyn std::error::Error>>
{
    for url in [
        "sqlite::memory:",
        "sqlite:file:raw-text-key-review?mode=memory&cache=shared",
    ] {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(url)
            .await?;
        let db = Database::<SqliteBackend>::new(pool);
        sqlx::raw_sql(
            "CREATE TABLE pragma_database_list (name TEXT, file TEXT);
             INSERT INTO pragma_database_list VALUES ('main', 'not-a-file');",
        )
        .execute(db.pool())
        .await?;
        assert_sqlite_text_key_review_refusal(&db, "SQLite memory pool has no ORM-owned keeper")
            .await?;
        db.pool().close().await;
    }
    let db = sqlite().await;
    let pool = db.pool();
    pool.set_connect_options((*pool.connect_options()).clone());
    assert_sqlite_text_key_review_refusal(&db, "SQLite memory pool has no ORM-owned keeper")
        .await?;
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_text_key_review_refuses_raw_file_lease_with_journal_off()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-no-journal-{}.sqlite",
        graphql_orm::uuid::Uuid::new_v4()
    ));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let db = Database::<SqliteBackend>::new(pool);
    sqlx::raw_sql(
        "CREATE TABLE __graphql_orm_migrations (
            version TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            description TEXT NOT NULL
         );
         INSERT INTO __graphql_orm_migrations VALUES ('prior', 'prior-time', 'prior plan');",
    )
    .execute(db.pool())
    .await?;
    let journal: String = sqlx::query_scalar("PRAGMA main.journal_mode = OFF")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(journal, "off");
    assert_sqlite_text_key_review_refusal(&db, "journal_mode=OFF").await?;
    assert_eq!(
        sqlx::query_as::<_, (String, String, String)>(
            "SELECT version, applied_at, description FROM __graphql_orm_migrations",
        )
        .fetch_all(db.pool())
        .await?,
        [("prior".into(), "prior-time".into(), "prior plan".into())],
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA main.journal_mode")
            .fetch_one(db.pool())
            .await?,
        "off",
    );
    db.pool().close().await;
    std::fs::remove_file(path)?;
    Ok(())
}

#[cfg(feature = "sqlite")]
async fn assert_sqlite_text_key_review_refusal(
    db: &Database<SqliteBackend>,
    expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    sqlx::raw_sql(
        "CREATE TABLE parent (id TEXT PRIMARY KEY, active INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE child (parent_id TEXT NOT NULL REFERENCES parent(id) ON DELETE CASCADE);
         CREATE INDEX original_parent_active ON parent (active DESC);
         INSERT INTO parent (rowid,id,active) VALUES (42,'kept',7);
         INSERT INTO child VALUES ('kept');",
    )
    .execute(db.pool())
    .await?;
    let (target, ownership) = sqlite_text_primary_key_target(db).await?;
    let catalog = "SELECT name, sql FROM main.sqlite_schema ORDER BY type, name";
    let before = sqlx::query_as::<_, (String, Option<String>)>(catalog)
        .fetch_all(db.pool())
        .await?;
    let manager = db.schema();
    let plan = manager
        .plan_owned_sqlite_text_primary_key_tightening(
            "tighten-key",
            "require a parent key",
            &target,
            &ownership,
            PlanOptions::managed_tables_only(),
            "parent",
        )
        .await?;
    let error = manager
        .apply_owned_migration(&plan, ApplyOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, RuntimeMigrationError::Database(source) if source.to_string().contains(expected)),
        "{error:?}"
    );
    assert_eq!(
        sqlx::query_as::<_, (String, Option<String>)>(catalog)
            .fetch_all(db.pool())
            .await?,
        before
    );
    assert_eq!(
        sqlx::query_as::<_, (i64, String, i64)>("SELECT rowid,id,active FROM parent")
            .fetch_all(db.pool())
            .await?,
        [(42, "kept".into(), 7)],
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT parent_id FROM child")
            .fetch_all(db.pool())
            .await?,
        ["kept"]
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
            .fetch_one(db.pool())
            .await?,
        1
    );
    Ok(())
}
