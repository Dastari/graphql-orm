// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres"))]

#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::prelude::*;

#[derive(GraphQLSchemaEntity, Clone, Debug)]
#[graphql_entity(
    table = "conditional_index_records",
    plural = "ConditionalIndexRecords"
)]
#[graphql_orm(conditional_index(
    name = "uidx_conditional_digest_active",
    columns = ["digest"],
    unique = true,
    predicate_field = "status",
    predicate_values = ["APPROVED", "PENDING"]
))]
#[allow(dead_code)]
struct ConditionalIndexRecord {
    #[primary_key]
    id: graphql_orm::uuid::Uuid,
    #[graphql_orm(min_length = 32, max_length = 32)]
    digest: Vec<u8>,
    status: String,
    lower: Option<i64>,
    #[graphql_orm(gt_field = "lower")]
    strict_upper: Option<i64>,
    #[graphql_orm(gte_field = "lower")]
    inclusive_upper: Option<i64>,
    #[graphql_orm(lt_field = "strict_upper")]
    strict_lower: Option<i64>,
    #[graphql_orm(lte_field = "inclusive_upper")]
    inclusive_lower: Option<i64>,
}

#[test]
fn conditional_index_metadata_hash_and_all_drift_dimensions_are_structural() {
    let target = SchemaModel::from_entities(&[ConditionalIndexRecord::metadata()]);
    let target_hash = target.stable_hash();
    let mut variants = Vec::new();

    let mut missing = target.clone();
    missing.tables[0].indexes.clear();
    variants.push(missing);

    let mut non_unique = target.clone();
    non_unique.tables[0].indexes[0].is_unique = false;
    variants.push(non_unique);

    let mut wrong_column = target.clone();
    wrong_column.tables[0].indexes[0].columns = &["status"];
    variants.push(wrong_column);

    for values in [&["PENDING"][..], &["APPROVED", "PENDING", "REVOKED"][..]] {
        let mut wrong_predicate = target.clone();
        wrong_predicate.tables[0].indexes[0]
            .predicate
            .as_mut()
            .expect("conditional predicate")
            .values = values;
        variants.push(wrong_predicate);
    }

    for current in variants {
        assert_ne!(current.stable_hash(), target_hash);
        let plan = build_migration_plan(
            #[cfg(feature = "sqlite")]
            DatabaseBackend::Sqlite,
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres,
            &current,
            &target,
        );
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(step, MigrationStep::CreateIndex { .. }))
        );
    }
}

#[cfg(feature = "sqlite")]
async fn database() -> graphql_orm::Result<Database<SqliteBackend>> {
    Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await
}

#[cfg(feature = "postgres")]
async fn database() -> graphql_orm::Result<Database<PostgresBackend>> {
    let pool = owned_postgres::OwnedPostgres::pool("conditional-indexes", 5)
        .await
        .map_err(|error| graphql_orm::Error::Configuration(error.to_string().into()))?;
    let database = Database::<PostgresBackend>::new(pool);
    graphql_orm::sqlx::query("DROP TABLE IF EXISTS conditional_index_records CASCADE")
        .execute(database.pool())
        .await?;
    Ok(database)
}

#[cfg(feature = "sqlite")]
async fn introspect(database: &Database<SqliteBackend>) -> graphql_orm::Result<SchemaModel> {
    introspect_sqlite_schema(database).await
}

#[cfg(feature = "postgres")]
async fn introspect(database: &Database<PostgresBackend>) -> graphql_orm::Result<SchemaModel> {
    introspect_postgres_schema(database).await
}

#[cfg(feature = "sqlite")]
const VALID_INSERT: &str = "INSERT INTO conditional_index_records
    (id, digest, status, lower, strict_upper, inclusive_upper, strict_lower, inclusive_lower)
    VALUES ('00000000-0000-0000-0000-000000000001',
    X'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    'PENDING', 1, 2, 1, 1, 1)";
#[cfg(feature = "postgres")]
const VALID_INSERT: &str = "INSERT INTO conditional_index_records
    (id, digest, status, lower, strict_upper, inclusive_upper, strict_lower, inclusive_lower)
    VALUES ('00000000-0000-0000-0000-000000000001',
    decode('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'hex'),
    'PENDING', 1, 2, 1, 1, 1)";

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn conditional_unique_index_is_idempotent_and_detects_predicate_tampering()
-> graphql_orm::Result<()> {
    let database = database().await?;
    let entities = [ConditionalIndexRecord::metadata()];
    let target = SchemaModel::from_entities(&entities);
    let version = format!("conditional-index-{}", graphql_orm::uuid::Uuid::new_v4());
    let plan = database
        .schema()
        .plan_migration_to_entities_with_options(
            &version,
            "conditional index",
            &entities,
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(plan.statements.iter().any(|statement| {
        statement.contains("UNIQUE INDEX")
            && statement.contains("WHERE")
            && statement.contains("'APPROVED', 'PENDING'")
    }));
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    graphql_orm::sqlx::query(VALID_INSERT)
        .execute(database.pool())
        .await?;

    #[cfg(feature = "sqlite")]
    let archived = VALID_INSERT
        .replace("000000000001", "000000000002")
        .replace("'PENDING'", "'ARCHIVED'");
    #[cfg(feature = "postgres")]
    let archived = VALID_INSERT
        .replace("000000000001", "000000000002")
        .replace("'PENDING'", "'ARCHIVED'");
    graphql_orm::sqlx::query(&archived)
        .execute(database.pool())
        .await?;
    let duplicate = VALID_INSERT.replace("000000000001", "000000000003");
    let error = graphql_orm::sqlx::query(&duplicate)
        .execute(database.pool())
        .await
        .expect_err("active digest uniqueness is enforced");
    assert_eq!(
        OrmPublicError::from_sqlx(&error).code,
        OrmErrorCode::ConstraintViolation
    );

    // SQL comparisons evaluate UNKNOWN for NULL, so nullable pairs pass.
    let nullable = VALID_INSERT
        .replace("000000000001", "000000000004")
        .replace(
            "'PENDING', 1, 2, 1, 1, 1",
            "'ARCHIVED', NULL, NULL, NULL, NULL, NULL",
        );
    graphql_orm::sqlx::query(&nullable)
        .execute(database.pool())
        .await?;
    let invalid_comparison = VALID_INSERT
        .replace("000000000001", "000000000005")
        .replace("'PENDING', 1, 2, 1, 1, 1", "'ARCHIVED', 2, 2, 2, 2, 2");
    assert!(
        graphql_orm::sqlx::query(&invalid_comparison)
            .execute(database.pool())
            .await
            .is_err()
    );

    let live = introspect(&database).await?;
    let clean = database
        .schema()
        .plan_migration("conditional-clean", "clean", &live, &target)?;
    assert!(
        clean.steps.iter().all(|step| !matches!(
            step.step,
            MigrationStep::DropIndex { .. } | MigrationStep::CreateIndex { .. }
        )),
        "conditional index must be restart-idempotent: {:?}",
        clean.steps
    );

    graphql_orm::sqlx::query("DROP INDEX uidx_conditional_digest_active")
        .execute(database.pool())
        .await?;
    graphql_orm::sqlx::query(
        "CREATE UNIQUE INDEX uidx_conditional_digest_active
         ON conditional_index_records (\"digest\")
         WHERE ((\"status\" IN ('PENDING', 'APPROVED', 'PENDING')))",
    )
    .execute(database.pool())
    .await?;
    let harmless_live = introspect(&database).await?;
    let harmless = database.schema().plan_migration(
        "conditional-harmless-canonicalization",
        "quoted, parenthesized, reordered and deduplicated",
        &harmless_live,
        &target,
    )?;
    assert!(
        harmless.steps.iter().all(|step| !matches!(
            step.step,
            MigrationStep::DropIndex { .. } | MigrationStep::CreateIndex { .. }
        )),
        "documented harmless predicate differences remain equivalent: {:?}",
        harmless.steps
    );

    graphql_orm::sqlx::query("DELETE FROM conditional_index_records WHERE status <> 'PENDING'")
        .execute(database.pool())
        .await?;
    #[cfg(feature = "sqlite")]
    let tampered_predicates = [
        ("status IN ('PENDING')", false),
        (
            "status IN ('APPROVED', 'PENDING') OR status IS NOT NULL",
            true,
        ),
        (
            "status IN ('APPROVED', 'PENDING') AND status IS NOT NULL",
            true,
        ),
        (
            "status IN ('APPROVED', 'PENDING') /* trailing managed-looking comment */",
            true,
        ),
    ];
    // PostgreSQL deliberately removes comments while storing an index expression,
    // so a comment-only spelling cannot be distinguished through pg_get_expr.
    #[cfg(feature = "postgres")]
    let tampered_predicates = [
        ("status IN ('PENDING')", false),
        (
            "status IN ('APPROVED', 'PENDING') OR status IS NOT NULL",
            true,
        ),
        (
            "status IN ('APPROVED', 'PENDING') AND status IS NOT NULL",
            true,
        ),
        ("lower(status) IN ('approved', 'pending')", true),
    ];
    for (predicate, opaque) in tampered_predicates {
        graphql_orm::sqlx::query("DROP INDEX uidx_conditional_digest_active")
            .execute(database.pool())
            .await?;
        graphql_orm::sqlx::query(&format!(
            "CREATE UNIQUE INDEX uidx_conditional_digest_active
             ON conditional_index_records (digest) WHERE {predicate}"
        ))
        .execute(database.pool())
        .await?;

        let tampered = introspect(&database).await?;
        let repair = database.schema().plan_migration(
            &version,
            "recorded version must fail",
            &tampered,
            &target,
        );
        if opaque {
            let error = repair.expect_err("opaque predicate drift must block automatic repair");
            assert!(
                error.to_string().contains("opaque catalog metadata"),
                "{error}"
            );
        } else {
            let repair = repair?;
            assert!(
                repair.steps.iter().any(|step| matches!(
                    step.step,
                    MigrationStep::DropIndex { .. } | MigrationStep::CreateIndex { .. }
                )),
                "representable predicate drift should produce index replacement: {predicate}"
            );
            database
                .schema()
                .apply_migration(&repair, ApplyOptions::default())
                .await
                .expect_err("recorded migration with conditional-index drift fails closed");
        }
    }

    #[cfg(feature = "postgres")]
    graphql_orm::sqlx::query("DROP TABLE IF EXISTS conditional_index_records CASCADE")
        .execute(database.pool())
        .await?;
    Ok(())
}

#[derive(GraphQLSchemaEntity, Clone, Debug)]
#[graphql_entity(
    table = "conditional_index_records",
    plural = "ConditionalPreflightRecords"
)]
#[graphql_orm(conditional_index(
    name = "uidx_preflight_digest",
    columns = ["digest"],
    unique = true,
    predicate_field = "status",
    predicate_values = ["status"]
))]
#[allow(dead_code)]
struct ConditionalPreflightRecord {
    #[primary_key]
    id: String,
    digest: String,
    status: Option<String>,
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn conditional_unique_preflight_respects_new_and_existing_predicate_columns()
-> graphql_orm::Result<()> {
    for (add_status, included, refused) in [
        (true, false, false),
        (false, true, true),
        (false, false, false),
    ] {
        let database = database().await?;
        let mut before = ConditionalPreflightRecord::metadata().clone();
        before.indexes = Box::new([]);
        if add_status {
            before.fields = before
                .fields
                .iter()
                .filter(|c| c.name != "status")
                .cloned()
                .collect::<Vec<_>>()
                .into_boxed_slice();
        }
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "preflight-v1",
                "before conditional index",
                &[Box::leak(Box::new(before))],
            )
            .await?;
        database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await?;
        let sql = if add_status {
            "INSERT INTO conditional_index_records (id, digest) VALUES ('1', 'same'), ('2', 'same')"
        } else if included {
            "INSERT INTO conditional_index_records (id, digest, status) VALUES ('1', 'same', 'status'), ('2', 'same', 'status')"
        } else {
            "INSERT INTO conditional_index_records (id, digest, status) VALUES ('1', 'same', 'outside'), ('2', 'same', 'outside'), ('3', 'same', 'status')"
        };
        graphql_orm::sqlx::query(sql)
            .execute(database.pool())
            .await?;
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "preflight-v2",
                "conditional index",
                &[ConditionalPreflightRecord::metadata()],
            )
            .await?;
        let result = database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await;
        if refused {
            let error = result.expect_err("duplicates inside the predicate must be refused");
            assert!(
                graphql_orm::graphql::orm::UniqueIndexDuplicates::from_error(&error).is_some(),
                "{error:?}"
            );
            assert_eq!(
                database.schema().current_version().await?,
                Some("preflight-v1".into())
            );
        } else {
            result?;
            assert_eq!(
                database.schema().current_version().await?,
                Some("preflight-v2".into())
            );
        }
    }
    Ok(())
}

#[derive(GraphQLSchemaEntity, Clone, Debug)]
#[graphql_entity(table = "dotted_index_records", plural = "DottedIndexRecords")]
#[graphql_orm(conditional_index(
    name = "idx_dotted_active",
    columns = ["id"],
    predicate_field = "status",
    predicate_values = ["ACTIVE", "PENDING"]
))]
#[allow(dead_code)]
struct DottedIndexRecord {
    #[primary_key]
    id: graphql_orm::uuid::Uuid,
    #[graphql_orm(db_column = "\"state.code\"")]
    status: String,
    #[graphql_orm(db_column = "status")]
    plain_status: String,
    #[graphql_orm(db_column = "\"\"\"status\"\"\"")]
    quoted_status: String,
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn conditional_index_with_literal_dotted_predicate_has_no_planned_changes()
-> graphql_orm::Result<()> {
    let database = database().await?;
    let entities = [DottedIndexRecord::metadata()];
    let plan = database
        .schema()
        .plan_migration_to_entities_with_options(
            "dotted-condition",
            "literal dotted predicate",
            &entities,
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(
        plan.statements
            .iter()
            .any(|statement| statement.contains("WHERE \"state.code\" IN"))
    );
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;

    let clean = database
        .schema()
        .plan_migration_to_entities_with_options(
            "dotted-condition-clean",
            "replan literal dotted predicate",
            &entities,
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(clean.steps.is_empty(), "{:?}", clean.steps);
    // Hand-built metadata can supply the same physical column without delimiters.
    let mut target = SchemaModel::from_entities(&entities);
    target.tables[0].indexes[0]
        .predicate
        .as_mut()
        .unwrap()
        .column = "state.code";
    let mut live = introspect(&database).await?;
    live.tables
        .retain(|table| table.table_name == "dotted_index_records");
    let clean = database.schema().plan_migration(
        "dotted-condition-raw-name",
        "replan using a raw predicate column name",
        &live,
        &target,
    )?;
    assert!(clean.steps.is_empty(), "{:?}", clean.steps);
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn conditional_index_detects_switch_from_quoted_name_to_plain_name() -> graphql_orm::Result<()>
{
    let database = database().await?;
    let mut quoted = SchemaModel::from_entities(&[DottedIndexRecord::metadata()]);
    quoted.tables[0].table_name = "quoted_index_records".to_owned();
    quoted.tables[0].indexes[0].name = "idx_quoted_active";
    let predicate = quoted.tables[0].indexes[0].predicate.as_mut().unwrap();
    predicate.column = "\"\"\"status\"\"\"";
    let only_test_table = |mut schema: SchemaModel| {
        schema
            .tables
            .retain(|table| table.table_name == "quoted_index_records");
        schema
    };
    let current = only_test_table(introspect(&database).await?);
    let plan = database.schema().plan_migration(
        "quoted-name",
        "index on the column whose name includes quotes",
        &current,
        &quoted,
    )?;
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;

    let live = only_test_table(introspect(&database).await?);
    let clean = database.schema().plan_migration(
        "quoted-name-clean",
        "replan the quoted-name index",
        &live,
        &quoted,
    )?;
    assert!(clean.steps.is_empty(), "{:?}", clean.steps);

    let mut plain = quoted;
    plain.tables[0].indexes[0]
        .predicate
        .as_mut()
        .unwrap()
        .column = "status";
    let change = database.schema().plan_migration(
        "quoted-name-to-plain",
        "switch predicate to the plain column",
        &live,
        &plain,
    )?;
    assert!(
        matches!(
            change.steps.as_slice(),
            [drop, create]
                if matches!(drop.step, MigrationStep::DropIndex { .. })
                    && matches!(create.step, MigrationStep::CreateIndex { .. })
        ),
        "{:?}",
        change.steps
    );
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn opaque_partial_index_differs_from_plain_index() -> graphql_orm::Result<()> {
    use graphql_orm::graphql::orm::{
        SchemaDiagnosticKind, render_migration_step, try_render_migration_step,
    };

    let database = database().await?;
    graphql_orm::sqlx::query(
        "CREATE TABLE conditional_index_records (id UUID PRIMARY KEY, digest BYTEA, status TEXT)",
    )
    .execute(database.pool())
    .await?;
    graphql_orm::sqlx::query(
        "CREATE UNIQUE INDEX uidx_conditional_digest_active
         ON conditional_index_records (digest) WHERE/* comment */lower(status) = 'pending'",
    )
    .execute(database.pool())
    .await?;

    let live = introspect(&database).await?;
    let live_index = &live.tables[0].indexes[0];
    let mut target = live.clone();
    target.tables[0].indexes[0].predicate = None;
    let predicate = live_index.predicate.as_ref().expect("partial index filter");
    assert!(predicate.column.is_empty());
    assert!(predicate.values[0].contains("pending"));
    assert_ne!(live_index, &target.tables[0].indexes[0]);
    assert_ne!(live.stable_hash(), target.stable_hash());

    let manager = database.schema();
    assert!(
        manager
            .validate(&live, &target)?
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == SchemaDiagnosticKind::IndexMismatch)
    );
    #[cfg(feature = "sqlite")]
    let backend = DatabaseBackend::Sqlite;
    #[cfg(feature = "postgres")]
    let backend = DatabaseBackend::Postgres;
    let error = manager
        .plan_migration("plain-index", "plain index", &live, &target)
        .expect_err("manager must report the unresolved index mismatch");
    assert!(error.to_string().contains("opaque catalog metadata"));
    assert!(
        build_migration_plan(backend, &live, &target)
            .steps
            .is_empty()
    );
    let mut no_index = target.clone();
    no_index.tables[0].indexes.clear();
    assert!(
        build_migration_plan(backend, &live, &no_index)
            .steps
            .is_empty()
    );

    let recreate_opaque = MigrationStep::CreateIndex {
        table_name: live.tables[0].table_name.clone(),
        index: live_index.clone(),
    };
    assert!(try_render_migration_step(backend, &recreate_opaque).is_err());

    let recreate_plan = build_migration_plan(backend, &target, &live);
    assert_eq!(recreate_plan.steps.len(), 2);
    let refusal = render_migration_step(backend, &recreate_opaque);
    assert_eq!(refusal.len(), 1);
    assert_eq!(recreate_plan.statements, refusal);
    for statement in [&refusal[0], &recreate_plan.statements[0]] {
        let error = graphql_orm::sqlx::query(statement)
            .execute(database.pool())
            .await
            .expect_err("recreating an opaque predicate must fail at execution");
        #[cfg(feature = "postgres")]
        assert_eq!(
            error.as_database_error().unwrap().message(),
            "opaque index predicate cannot be recreated"
        );
        #[cfg(feature = "sqlite")]
        assert!(error.as_database_error().is_some(), "{error}");
    }

    #[cfg(feature = "postgres")]
    {
        // The predicate has the usual closed-set spelling, but only indexes
        // using the default catalog operator class can decode it as such.
        graphql_orm::sqlx::query(
            "CREATE INDEX idx_nondefault_operator_class
             ON conditional_index_records (status text_pattern_ops) WHERE status IN ('A', 'B')",
        )
        .execute(database.pool())
        .await?;
        let live = introspect(&database).await?;
        let predicate = live.tables[0]
            .indexes
            .iter()
            .find(|index| index.name == "idx_nondefault_operator_class")
            .and_then(|index| index.predicate.as_ref())
            .expect("filtered index with nondefault operator class");
        assert!(predicate.column.is_empty());
        assert!(predicate.values.iter().any(|part| part.contains("ANY")));
    }
    Ok(())
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires test-owned PostgreSQL container"]
async fn postgres_closed_set_predicates_round_trip() -> graphql_orm::Result<()> {
    let database = database().await?;
    let manager = database.schema();
    let mut target = SchemaModel::from_entities(&[ConditionalIndexRecord::metadata()]);
    let single = SchemaModel::from_entities(&[ConditionalPreflightRecord::metadata()]);
    target.tables[0]
        .indexes
        .push(single.tables[0].indexes[0].clone());

    let before = introspect(&database).await?;
    let plan = manager.plan_migration(
        "closed-sets",
        "create conditional indexes",
        &before,
        &target,
    )?;
    manager
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    let live = introspect(&database).await?;
    for declared in &target.tables[0].indexes {
        let actual = live.tables[0]
            .indexes
            .iter()
            .find(|index| index.name == declared.name)
            .expect("created index");
        assert_eq!(actual.predicate, declared.predicate, "{}", declared.name);
    }
    let second = manager.plan_migration("closed-sets-v2", "replan", &live, &target)?;
    assert!(second.steps.is_empty(), "{:?}", second.steps);
    Ok(())
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires test-owned PostgreSQL container"]
async fn postgres_covering_index_preserves_key_and_include_columns() -> graphql_orm::Result<()> {
    use graphql_orm::graphql::orm::IndexDirection;

    let database = database().await?;
    graphql_orm::sqlx::query(
        "CREATE TABLE conditional_index_records (id UUID PRIMARY KEY, digest BYTEA, status TEXT)",
    )
    .execute(database.pool())
    .await?;
    graphql_orm::sqlx::query(
        "CREATE INDEX idx_covering ON conditional_index_records (digest DESC) INCLUDE (status)",
    )
    .execute(database.pool())
    .await?;

    let live = introspect(&database).await?;
    let index = &live.tables[0].indexes[0];
    assert_eq!(index.columns, ["digest"]);
    assert_eq!(index.column_directions, [IndexDirection::Desc]);
    let opaque = index.predicate.as_ref().expect("covering index marker");
    assert!(opaque.column.is_empty());
    assert_eq!(opaque.values[0], "INCLUDE");
    let details: serde_json::Value =
        serde_json::from_str(opaque.values[1]).expect("covering index catalog details");
    assert_eq!(details["columns"], serde_json::json!(["status"]));
    assert_eq!(details["has_filter"], false);
    assert!(details["filter"].is_null());
    let mut target = live.clone();
    target.tables[0].indexes[0].predicate = None;
    assert_ne!(index, &target.tables[0].indexes[0]);
    assert!(
        build_migration_plan(DatabaseBackend::Postgres, &live, &target)
            .steps
            .is_empty()
    );
    Ok(())
}

fn plain_index_metadata() -> EntityMetadata {
    let mut metadata = ConditionalPreflightRecord::metadata().clone();
    metadata.fields[0].is_generated = false;
    metadata.indexes = Box::new([IndexDef::new("uidx_preflight_digest", &["digest"]).unique()]);
    metadata
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn runtime_mutation_baseline_refuses_conflicting_opaque_index()
-> Result<(), Box<dyn std::error::Error>> {
    let db = database().await?;
    let manager = db.schema();
    let schema = RuntimeSchema::from_static_entities(&[&plain_index_metadata()])?.validate()?;
    let target = schema.physical_schema::<TestBackend>(Default::default())?;
    let ownership = ManagedTableSet::new(["conditional_index_records".into()])?;
    let schema = std::sync::Arc::new(schema);
    let plan = manager
        .plan_owned_migration(
            "baseline-v1",
            "plain index",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    manager
        .apply_owned_migration(&plan, ApplyOptions::default())
        .await?;
    manager
        .runtime_mutation_environment(schema.clone(), &target, &ownership)
        .await?;

    replace_with_opaque_index(&db).await?;
    let result = manager
        .runtime_mutation_environment(schema, &target, &ownership)
        .await;
    assert!(matches!(
        result,
        Err(RuntimeMigrationError::Diagnostics(ref diagnostics))
            if diagnostics.0.iter().any(|d| d.code == RuntimeMigrationDiagnosticCode::BaselineMismatch)
    ));
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn staged_migrations_refuse_opaque_conflicts_before_recording_history()
-> graphql_orm::Result<()> {
    let db = database().await?;
    let version = graphql_orm::uuid::Uuid::new_v4();
    let plain = SchemaModel::from_entities(&[&plain_index_metadata()]);
    let first =
        SchemaStage::from_schema_model(format!("{version}-v1"), "plain index", plain.clone());
    db.apply_schema_stages(std::slice::from_ref(&first)).await?;
    replace_with_opaque_index(&db).await?;

    let mut without_index = plain.clone();
    without_index.tables[0].indexes.clear();
    let omit = SchemaStage::from_schema_model(format!("{version}-v2"), "omit index", without_index);
    let reintroduce =
        SchemaStage::from_schema_model(format!("{version}-v3"), "declare plain index", plain);
    let stages = [first, omit, reintroduce];
    for result in [
        db.plan_schema_stages(&stages).await.map(|_| ()),
        db.apply_schema_stages(&stages).await,
    ] {
        let error = result.expect_err("pending stages must keep checking the live opaque index");
        assert!(
            error.to_string().contains("opaque catalog metadata"),
            "{error}"
        );
    }
    assert_eq!(
        db.schema().current_version().await?.as_deref(),
        Some(stages[0].version.as_str())
    );

    let abi = SchemaAbi::new(stages.to_vec())?;
    let error = db
        .schema()
        .plan_upgrade(&abi, &stages[2].version)
        .await
        .expect_err("ABI staging must preserve opaque indexes across pending stages");
    assert!(
        error.to_string().contains("opaque catalog metadata"),
        "{error}"
    );

    db.apply_schema_stages(&stages[..2]).await?;
    let error = db
        .plan_schema_stages(&stages)
        .await
        .expect_err("recorded stages must not hide live indexes");
    assert!(
        error.to_string().contains("opaque catalog metadata"),
        "{error}"
    );
    assert_eq!(
        db.schema().current_version().await?.as_deref(),
        Some(stages[1].version.as_str())
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
type TestBackend = SqliteBackend;
#[cfg(feature = "postgres")]
type TestBackend = PostgresBackend;

async fn replace_with_opaque_index(db: &Database<TestBackend>) -> graphql_orm::Result<()> {
    graphql_orm::sqlx::query("DROP INDEX uidx_preflight_digest")
        .execute(db.pool())
        .await?;
    graphql_orm::sqlx::query(
        "CREATE UNIQUE INDEX uidx_preflight_digest ON conditional_index_records (digest)
         WHERE lower(status) = 'pending'",
    )
    .execute(db.pool())
    .await?;
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_nonbinary_index_is_opaque_and_survives_table_rebuild() -> graphql_orm::Result<()> {
    let db = database().await?;
    graphql_orm::sqlx::raw_sql(
        "CREATE TABLE conditional_index_records (id TEXT NOT NULL PRIMARY KEY, digest TEXT, status TEXT);
         CREATE INDEX idx_collation ON conditional_index_records (digest COLLATE NOCASE);
         CREATE INDEX idx_partial ON conditional_index_records (digest) WHERE lower(status) = 'pending';",
    )
    .execute(db.pool())
    .await?;
    let live = introspect(&db).await?;
    let backend = DatabaseBackend::Sqlite;
    let mut target = live.clone();
    for index in &mut target.tables[0].indexes {
        assert!(
            index.predicate.take().is_some_and(|p| p.column.is_empty()),
            "{}",
            index.name
        );
    }
    assert!(try_build_migration_plan(backend, &live, &target).is_err());
    assert_eq!(
        build_migration_plan(backend, &live, &target)
            .statements
            .len(),
        1
    );
    target.tables[0].indexes.clear();
    assert!(
        try_build_migration_plan(backend, &live, &target)?
            .steps
            .is_empty()
    );

    let catalog_sql = "SELECT sql FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'conditional_index_records'
                       AND sql IS NOT NULL ORDER BY name";
    let before: Vec<String> = graphql_orm::sqlx::query_scalar(catalog_sql)
        .fetch_all(db.pool())
        .await?;
    target.tables[0]
        .columns
        .iter_mut()
        .find(|column| column.name == "status")
        .unwrap()
        .nullable = false;
    let plan =
        db.schema()
            .plan_migration("rebuild-opaque", "retain catalog indexes", &live, &target)?;
    db.schema()
        .apply_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await?;
    let after: Vec<String> = graphql_orm::sqlx::query_scalar(catalog_sql)
        .fetch_all(db.pool())
        .await?;
    assert_eq!(before, after);
    Ok(())
}

#[cfg(feature = "sqlite")]
#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "requests",
    schema_policy = "managed",
    index(
        name = "idx_requests_pending_expiry",
        columns = ["status", "expires_at"]
    )
)]
struct AdoptedRequestRecord {
    #[primary_key]
    #[sortable]
    #[graphql_orm(auto_generated = false)]
    id: String,
    status: String,
    expires_at: i64,
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_opt_in_opaque_partial_index_replacement_requires_allowlist_and_destructive_apply()
-> graphql_orm::Result<()> {
    let db = Database::<SqliteBackend>::connect_sqlite_with_options(
        "sqlite::memory:",
        graphql_orm::db::ConnectionOptions::default().max_connections(1),
    )
    .await?;
    for sql in [
        "CREATE TABLE requests (id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL, expires_at INTEGER NOT NULL)",
        "CREATE INDEX idx_requests_pending_expiry ON requests(expires_at) WHERE status = 'pending'",
        "INSERT INTO requests (id, status, expires_at) VALUES ('r1', 'pending', 100), ('r2', 'done', 200)",
    ] {
        graphql_orm::sqlx::query(sql).execute(db.pool()).await?;
    }

    // 1. Default PlanOptions::managed_tables_only() fails closed with the exact mismatch message,
    //    and PlanOptions remains Copy and struct-literal constructible.
    let options = PlanOptions {
        ignore_unmanaged_tables: true,
    };
    let err = db
        .schema()
        .plan_migration_to_entities_with_options(
            "adopt-default",
            "default rejects opaque conflict",
            &[AdoptedRequestRecord::metadata()],
            options,
        )
        .await
        .expect_err("default options must fail closed on opaque partial index conflict");
    assert!(
        err.to_string().contains(
            "Index requests.idx_requests_pending_expiry has opaque catalog metadata and differs from the declaration"
        ),
        "{err}"
    );

    // 2. Allowlisting a different index or table still fails closed.
    for wrong_replacements in [
        OpaqueIndexReplacements::new().allow("requests", "idx_other_index"),
        OpaqueIndexReplacements::new().allow("other_table", "idx_requests_pending_expiry"),
    ] {
        let err = db
            .schema()
            .plan_migration_to_entities_with_replacements(
                "adopt-wrong",
                "mismatched allowlist must still reject",
                &[AdoptedRequestRecord::metadata()],
                options,
                &wrong_replacements,
            )
            .await
            .expect_err("unrelated allowlist entry must still fail closed");
        assert!(
            err.to_string().contains(
                "Index requests.idx_requests_pending_expiry has opaque catalog metadata and differs from the declaration"
            ),
            "{err}"
        );
    }

    // 3. Case-variant and SQLite-quoted allowlist spellings match the reviewed pair.
    for variant in [
        OpaqueIndexReplacements::new().allow("Requests", "IDX_REQUESTS_PENDING_EXPIRY"),
        OpaqueIndexReplacements::new()
            .allow_all([("\"requests\"", "\"idx_requests_pending_expiry\"")]),
    ] {
        let variant_plan = db
            .schema()
            .plan_migration_to_entities_with_replacements(
                "adopt-variant",
                "case or quoted allowlist",
                &[AdoptedRequestRecord::metadata()],
                options,
                &variant,
            )
            .await?;
        assert_eq!(variant_plan.steps.len(), 2);
        assert_eq!(variant_plan.steps[0].risk, MigrationRisk::Destructive);
        assert!(matches!(
            variant_plan.steps[0].step,
            MigrationStep::DropIndex {
                ref table_name,
                ref index_name,
            } if table_name == "requests" && index_name == "idx_requests_pending_expiry"
        ));
        assert!(matches!(
            variant_plan.steps[1].step,
            MigrationStep::CreateIndex {
                ref table_name,
                ref index,
            } if table_name == "requests" && index.name == "idx_requests_pending_expiry"
        ));
    }

    // 4. Exact allowlist plans DropIndex + CreateIndex as Destructive, refuses apply without
    //    allow_destructive, and applies cleanly with allow_destructive: true.
    let replacements =
        OpaqueIndexReplacements::new().allow("requests", "idx_requests_pending_expiry");
    assert!(!replacements.is_empty());
    assert_eq!(
        replacements.iter().collect::<Vec<_>>(),
        vec![("requests", "idx_requests_pending_expiry")]
    );
    let plan = db
        .schema()
        .plan_migration_to_entities_with_replacements(
            "adopt-requests",
            "replace reviewed legacy partial index",
            &[AdoptedRequestRecord::metadata()],
            options,
            &replacements,
        )
        .await?;
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(plan.steps[0].risk, MigrationRisk::Destructive);

    let refused = db
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect_err("destructive index replacement must require allow_destructive");
    assert!(
        refused.to_string().contains("destructive"),
        "expected destructive refusal, got: {refused}"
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

    let partial: i64 = graphql_orm::sqlx::query_scalar(
        "SELECT partial FROM pragma_index_list('requests') WHERE name = 'idx_requests_pending_expiry'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(partial, 0, "replaced index must no longer be partial");

    let columns: Vec<String> = graphql_orm::sqlx::query_scalar(
        "SELECT name FROM pragma_index_info('idx_requests_pending_expiry') ORDER BY seqno",
    )
    .fetch_all(db.pool())
    .await?;
    assert_eq!(columns, vec!["status", "expires_at"]);

    let rows: Vec<(String, String, i64)> =
        graphql_orm::sqlx::query_as("SELECT id, status, expires_at FROM requests ORDER BY id")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![
            ("r1".into(), "pending".into(), 100),
            ("r2".into(), "done".into(), 200),
        ]
    );

    // 5. Re-planning with default options is now clean and empty.
    let replan = db
        .schema()
        .plan_migration_to_entities_with_options(
            "adopt-requests-replan",
            "verify clean after replacement",
            &[AdoptedRequestRecord::metadata()],
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert!(replan.steps.is_empty(), "{replan:?}");
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_owned_migration_opt_in_opaque_partial_index_replacement() -> graphql_orm::Result<()>
{
    let db = Database::<SqliteBackend>::connect_sqlite_with_options(
        "sqlite::memory:",
        graphql_orm::db::ConnectionOptions::default().max_connections(1),
    )
    .await?;
    for sql in [
        "CREATE TABLE requests (id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL, expires_at INTEGER NOT NULL)",
        "CREATE INDEX idx_requests_pending_expiry ON requests(expires_at) WHERE status = 'pending'",
        "INSERT INTO requests (id, status, expires_at) VALUES ('r1', 'pending', 100)",
    ] {
        graphql_orm::sqlx::query(sql).execute(db.pool()).await?;
    }

    let target = OwnedSchemaModel::from(&SchemaModel::from_entities(&[
        AdoptedRequestRecord::metadata(),
    ]));
    let ownership = ManagedTableSet::new(["requests".into()]).expect("valid ownership");

    // Default owned planning fails closed on opaque partial index conflict.
    assert!(
        db.schema()
            .plan_owned_migration(
                "owned-default",
                "default rejects opaque conflict",
                &target,
                &ownership,
                PlanOptions::managed_tables_only(),
            )
            .await
            .is_err()
    );

    // Scoped allowlist plans DropIndex + CreateIndex and applies cleanly with allow_destructive.
    let replacements =
        OpaqueIndexReplacements::new().allow("requests", "idx_requests_pending_expiry");
    let plan = db
        .schema()
        .plan_owned_migration_with_replacements(
            "owned-replace",
            "replace reviewed opaque partial index",
            &target,
            &ownership,
            PlanOptions::managed_tables_only(),
            &replacements,
        )
        .await
        .expect("allowlisted owned plan should succeed");
    assert_eq!(plan.steps().len(), 2);
    assert_eq!(plan.steps()[0].risk(), MigrationRisk::Destructive);

    assert!(
        db.schema()
            .apply_owned_migration(&plan, ApplyOptions::default())
            .await
            .is_err(),
        "destructive owned replacement must require allow_destructive"
    );

    db.schema()
        .apply_owned_migration(
            &plan,
            ApplyOptions {
                allow_destructive: true,
                ..Default::default()
            },
        )
        .await
        .expect("allowlisted owned replacement should apply cleanly");

    let partial: i64 = graphql_orm::sqlx::query_scalar(
        "SELECT partial FROM pragma_index_list('requests') WHERE name = 'idx_requests_pending_expiry'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(partial, 0);

    let replan = db
        .schema()
        .plan_owned_migration(
            "owned-replan",
            "verify clean after replacement",
            &target,
            &ownership,
            PlanOptions::managed_tables_only(),
        )
        .await
        .expect("replan after replacement should succeed");
    assert!(replan.steps().is_empty());
    Ok(())
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires test-owned PostgreSQL container"]
async fn postgres_unmodeled_index_options_are_opaque() -> graphql_orm::Result<()> {
    let db = database().await?;
    graphql_orm::sqlx::raw_sql(
        r#"CREATE TABLE conditional_index_records (id BIGINT PRIMARY KEY, label TEXT, tags TEXT[]);
           CREATE INDEX idx_opclass ON conditional_index_records (label text_pattern_ops);
           CREATE INDEX idx_collation ON conditional_index_records (label COLLATE "C");
           CREATE INDEX idx_nulls_first ON conditional_index_records (label ASC NULLS FIRST);
           CREATE INDEX idx_nulls_last ON conditional_index_records (label DESC NULLS LAST);
           CREATE INDEX idx_hash ON conditional_index_records USING hash (label);
           CREATE INDEX idx_gin ON conditional_index_records USING gin (tags);
           CREATE INDEX idx_brin ON conditional_index_records USING brin (label);"#,
    )
    .execute(db.pool())
    .await?;
    let live = introspect(&db).await?;
    let backend = DatabaseBackend::Postgres;
    let mut target = live.clone();
    assert_eq!(target.tables[0].indexes.len(), 7);
    for index in &mut target.tables[0].indexes {
        let marker = index
            .predicate
            .take()
            .expect("unmodeled index must be opaque");
        assert!(marker.column.is_empty());
        assert_eq!(marker.values[0], "INDEX DEFINITION");
        assert!(marker.values[1].contains(index.name));
    }
    assert!(try_build_migration_plan(backend, &live, &target).is_err());
    target.tables[0].indexes.clear();
    assert!(
        try_build_migration_plan(backend, &live, &target)?
            .steps
            .is_empty()
    );
    Ok(())
}
