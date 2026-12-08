#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::{graphql::orm::*, prelude::*};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn approved_options() -> ApplyOptions {
    ApplyOptions {
        allow_destructive: true,
        ..Default::default()
    }
}

async fn setup(sql: &[&str]) -> graphql_orm::Result<Database<SqliteBackend>> {
    let db = Database::<SqliteBackend>::connect_sqlite_with_options(
        "sqlite::memory:",
        graphql_orm::db::ConnectionOptions::default().max_connections(1),
    )
    .await?;
    for statement in sql {
        sqlx::query(statement).execute(db.pool()).await?;
    }
    Ok(db)
}

fn owned_table(table_name: &str) -> ManagedTableSet {
    ManagedTableSet::new([table_name.to_string()]).expect("valid managed table name")
}

fn assert_destructive(plan: &OwnedPlannedMigration) {
    assert!(
        !plan.steps().is_empty(),
        "expected non-empty migration plan"
    );
    assert!(
        plan.steps()
            .iter()
            .any(|step| step.risk() == MigrationRisk::Destructive),
        "expected MigrationRisk::Destructive step, got: {:?}",
        plan.steps()
            .iter()
            .map(OwnedPlannedMigrationStep::risk)
            .collect::<Vec<_>>()
    );
}

fn assert_unsupported_capability(err: &RuntimeMigrationError, context: &str) {
    assert!(
        matches!(
            err,
            RuntimeMigrationError::Database(source)
                if source.to_string().contains("UnsupportedCapability")
        ),
        "expected Database(UnsupportedCapability) for {context}, got: {err:?}"
    );
}

async fn clean_after_migration(
    db: &Database<SqliteBackend>,
    target: &SchemaModel,
) -> graphql_orm::Result<()> {
    let actual = introspect_sqlite_schema(db.pool()).await?;
    assert!(
        diff_schema_models_for_backend(DatabaseBackend::Sqlite, &actual, target)
            .steps
            .is_empty(),
        "unexpected post-migration diff"
    );
    assert!(
        !db.schema().validate(&actual, target)?.has_errors(),
        "schema validation reported errors after migration"
    );
    let replan = db
        .schema()
        .plan_migration("replan", "verify converged", &actual, target)?;
    assert!(replan.steps.is_empty(), "expected empty replan: {replan:?}");
    Ok(())
}

async fn assert_no_temp_rebuild_tables(db: &Database<SqliteBackend>) -> graphql_orm::Result<()> {
    let leftovers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM main.sqlite_master WHERE name LIKE '__graphql_orm_%_new'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(leftovers, 0, "unexpected leftover temporary rebuild table");
    Ok(())
}

async fn plan_column_type_change(
    db: &Database<SqliteBackend>,
    table_name: &str,
    column_name: &str,
    new_sql_type: &str,
) -> Result<(OwnedPlannedMigration, SchemaModel), Box<dyn std::error::Error>> {
    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    let table = target
        .tables
        .iter_mut()
        .find(|t| t.table_name == table_name)
        .expect("table must exist in introspected schema");
    let column = table
        .columns
        .iter_mut()
        .find(|c| c.name == column_name)
        .expect("column must exist in introspected schema");
    column.sql_type = new_sql_type.to_string();

    let owned_target = OwnedSchemaModel::from(&target);
    let plan = db
        .schema()
        .plan_owned_migration(
            "widen_column_type",
            "change column SQL type",
            &owned_target,
            &owned_table(table_name),
            PlanOptions::managed_tables_only(),
        )
        .await?;
    Ok((plan, target))
}

#[tokio::test]
async fn integer_to_real_exact_values_plan_destructive_and_rebuild_accurately() -> TestResult {
    let db = setup(&[
        "CREATE TABLE metrics (id TEXT PRIMARY KEY NOT NULL, amount INTEGER NOT NULL)",
        "INSERT INTO metrics (rowid, id, amount) VALUES \
         (10, 'r42', 42), \
         (20, 'r0', 0), \
         (30, 'rneg1', -1), \
         (40, 'rmax_safe', 9007199254740992), \
         (50, 'rmin_safe', -9007199254740992)",
    ])
    .await?;

    let (plan, target) = plan_column_type_change(&db, "metrics", "amount", "REAL").await?;

    // Plan-time classification MUST remain Destructive (Option A).
    assert_destructive(&plan);
    assert!(
        db.schema()
            .apply_owned_migration(&plan, ApplyOptions::default())
            .await
            .is_err(),
        "destructive INTEGER -> REAL plan must be refused without allow_destructive"
    );

    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;

    let rows: Vec<(i64, String, String, f64)> =
        sqlx::query_as("SELECT rowid, id, typeof(amount), amount FROM metrics ORDER BY rowid")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![
            (10, "r42".into(), "real".into(), 42.0_f64),
            (20, "r0".into(), "real".into(), 0.0_f64),
            (30, "rneg1".into(), "real".into(), -1.0_f64),
            (
                40,
                "rmax_safe".into(),
                "real".into(),
                9_007_199_254_740_992.0_f64,
            ),
            (
                50,
                "rmin_safe".into(),
                "real".into(),
                -9_007_199_254_740_992.0_f64,
            ),
        ]
    );
    assert_no_temp_rebuild_tables(&db).await?;
    clean_after_migration(&db, &target).await?;
    Ok(())
}

#[tokio::test]
async fn integer_to_real_preserves_integer_primary_key_when_widening_other_column() -> TestResult {
    let db = setup(&[
        "CREATE TABLE readings (id INTEGER PRIMARY KEY AUTOINCREMENT, score BIGINT NOT NULL)",
        "INSERT INTO readings (id, score) VALUES (7, 42), (99, -9007199254740992)",
        "DELETE FROM readings WHERE id = 99",
    ])
    .await?;

    let (plan, target) =
        plan_column_type_change(&db, "readings", "score", "DOUBLE PRECISION").await?;
    assert_destructive(&plan);

    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;

    let row: (i64, i64, String, f64) =
        sqlx::query_as("SELECT rowid, id, typeof(score), score FROM readings")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(row, (7, 7, "real".into(), 42.0_f64));
    let seq: i64 =
        sqlx::query_scalar("SELECT seq FROM main.sqlite_sequence WHERE name = 'readings'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(seq, 99);
    assert_no_temp_rebuild_tables(&db).await?;
    clean_after_migration(&db, &target).await?;
    Ok(())
}

#[tokio::test]
async fn integer_to_real_lossy_integers_fail_closed_and_leave_table_untouched() -> TestResult {
    for (label, value) in [
        ("two_pow_53_plus_1", 9_007_199_254_740_993_i64),
        ("neg_two_pow_53_minus_1", -9_007_199_254_740_993_i64),
        ("i64_max", i64::MAX),
        ("i64_min", i64::MIN),
    ] {
        let db = setup(&[
            "CREATE TABLE metrics (id TEXT PRIMARY KEY NOT NULL, amount INTEGER NOT NULL)",
            "INSERT INTO metrics (id, amount) VALUES ('exact', 42)",
        ])
        .await?;
        sqlx::query("INSERT INTO metrics (id, amount) VALUES ('lossy', ?)")
            .bind(value)
            .execute(db.pool())
            .await?;

        let before_ddl: String = sqlx::query_scalar(
            "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'metrics'",
        )
        .fetch_one(db.pool())
        .await?;

        let (plan, _) = plan_column_type_change(&db, "metrics", "amount", "REAL").await?;
        assert_destructive(&plan);

        let err = db
            .schema()
            .apply_owned_migration(&plan, approved_options())
            .await
            .expect_err(&format!(
                "expected lossy integer case {label} to fail closed"
            ));
        assert_unsupported_capability(&err, label);

        let after_ddl: String = sqlx::query_scalar(
            "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'metrics'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(
            after_ddl, before_ddl,
            "DDL changed on failed rebuild ({label})"
        );

        let rows: Vec<(String, String, i64)> =
            sqlx::query_as("SELECT id, typeof(amount), amount FROM metrics ORDER BY id")
                .fetch_all(db.pool())
                .await?;
        assert_eq!(
            rows,
            vec![
                ("exact".into(), "integer".into(), 42),
                ("lossy".into(), "integer".into(), value),
            ],
            "rows mutated on failed rebuild ({label})"
        );
        assert_no_temp_rebuild_tables(&db).await?;
    }
    Ok(())
}

#[tokio::test]
async fn integer_to_real_preserves_non_integer_storage_classes_identically() -> TestResult {
    let db = setup(&[
        "CREATE TABLE mixed_values (id TEXT PRIMARY KEY NOT NULL, amount INTEGER)",
        "INSERT INTO mixed_values (rowid, id, amount) VALUES \
         (1, 'int_row', 42), \
         (2, 'null_row', NULL), \
         (3, 'real_row', 42.5), \
         (4, 'text_word', 'not_a_number'), \
         (5, 'text_hex', '0x10'), \
         (6, 'blob_row', X'DEADBEEF')",
    ])
    .await?;

    let (plan, target) = plan_column_type_change(&db, "mixed_values", "amount", "REAL").await?;
    assert_destructive(&plan);

    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;

    let rows: Vec<(i64, String, String, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT rowid, id, typeof(amount), CAST(amount AS BLOB) FROM mixed_values ORDER BY rowid",
    )
    .fetch_all(db.pool())
    .await?;
    assert_eq!(
        rows,
        vec![
            (1, "int_row".into(), "real".into(), Some(b"42.0".to_vec())),
            (2, "null_row".into(), "null".into(), None),
            (3, "real_row".into(), "real".into(), Some(b"42.5".to_vec())),
            (
                4,
                "text_word".into(),
                "text".into(),
                Some(b"not_a_number".to_vec()),
            ),
            (5, "text_hex".into(), "text".into(), Some(b"0x10".to_vec())),
            (
                6,
                "blob_row".into(),
                "blob".into(),
                Some(vec![0xDE, 0xAD, 0xBE, 0xEF]),
            ),
        ]
    );

    let real_value: f64 =
        sqlx::query_scalar("SELECT amount FROM mixed_values WHERE id = 'real_row'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(real_value, 42.5_f64);

    assert_no_temp_rebuild_tables(&db).await?;
    clean_after_migration(&db, &target).await?;
    Ok(())
}

#[tokio::test]
async fn real_to_integer_and_text_to_real_on_populated_tables_remain_rejected() -> TestResult {
    // REAL -> INTEGER with integral float 42.0 must remain rejected.
    let db = setup(&[
        "CREATE TABLE measurements (id TEXT PRIMARY KEY NOT NULL, amount REAL NOT NULL)",
        "INSERT INTO measurements (id, amount) VALUES ('one', 42.0)",
    ])
    .await?;
    let before_ddl: String = sqlx::query_scalar(
        "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'measurements'",
    )
    .fetch_one(db.pool())
    .await?;

    let (plan, _) = plan_column_type_change(&db, "measurements", "amount", "INTEGER").await?;
    assert_destructive(&plan);

    let err = db
        .schema()
        .apply_owned_migration(&plan, approved_options())
        .await
        .expect_err("REAL -> INTEGER on populated table must be rejected");
    assert_unsupported_capability(&err, "REAL -> INTEGER");
    let after_ddl: String = sqlx::query_scalar(
        "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'measurements'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(after_ddl, before_ddl);
    let row: (String, f64) =
        sqlx::query_as("SELECT typeof(amount), amount FROM measurements WHERE id = 'one'")
            .fetch_one(db.pool())
            .await?;
    assert_eq!(row, ("real".into(), 42.0_f64));
    assert_no_temp_rebuild_tables(&db).await?;

    // TEXT -> REAL with numeric text '42.5' must also remain rejected.
    let db_text = setup(&[
        "CREATE TABLE text_values (id TEXT PRIMARY KEY NOT NULL, amount TEXT NOT NULL)",
        "INSERT INTO text_values (id, amount) VALUES ('one', '42.5')",
    ])
    .await?;
    let (plan_text, _) = plan_column_type_change(&db_text, "text_values", "amount", "REAL").await?;
    let err_text = db_text
        .schema()
        .apply_owned_migration(&plan_text, approved_options())
        .await
        .expect_err("TEXT -> REAL coercing text to real must be rejected");
    assert_unsupported_capability(&err_text, "TEXT -> REAL");
    let text_row: (String, String) =
        sqlx::query_as("SELECT typeof(amount), amount FROM text_values WHERE id = 'one'")
            .fetch_one(db_text.pool())
            .await?;
    assert_eq!(text_row, ("text".into(), "42.5".into()));
    assert_no_temp_rebuild_tables(&db_text).await?;
    Ok(())
}

#[tokio::test]
async fn integer_to_real_with_unique_index_succeeds_and_keeps_uniqueness_enforced() -> TestResult {
    // Case 1: standalone CREATE UNIQUE INDEX on the widened column.
    let db = setup(&[
        "CREATE TABLE scores (id TEXT PRIMARY KEY NOT NULL, rank INTEGER NOT NULL)",
        "CREATE UNIQUE INDEX idx_scores_rank ON scores (rank)",
        "INSERT INTO scores (id, rank) VALUES ('a', 42), ('b', -7), ('c', 9007199254740992)",
    ])
    .await?;

    let (plan, target) = plan_column_type_change(&db, "scores", "rank", "REAL").await?;
    assert_destructive(&plan);

    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;

    let rows: Vec<(String, String, f64)> =
        sqlx::query_as("SELECT id, typeof(rank), rank FROM scores ORDER BY id")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![
            ("a".into(), "real".into(), 42.0_f64),
            ("b".into(), "real".into(), -7.0_f64),
            ("c".into(), "real".into(), 9_007_199_254_740_992.0_f64),
        ]
    );
    // Unique index must remain enforced after rebuild.
    assert!(
        sqlx::query("INSERT INTO scores (id, rank) VALUES ('dup_real', 42.0)")
            .execute(db.pool())
            .await
            .is_err(),
        "duplicate REAL value must violate unique index"
    );
    assert!(
        sqlx::query("INSERT INTO scores (id, rank) VALUES ('dup_int', 42)")
            .execute(db.pool())
            .await
            .is_err(),
        "duplicate INTEGER value must violate unique index"
    );
    let idx_sql: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM main.sqlite_master WHERE type = 'index' AND name = 'idx_scores_rank'",
    )
    .fetch_optional(db.pool())
    .await?;
    assert!(idx_sql.is_some(), "unique index must be recreated");
    assert_no_temp_rebuild_tables(&db).await?;
    clean_after_migration(&db, &target).await?;

    // Case 2: inline column UNIQUE constraint on the widened column.
    let db_inline = setup(&[
        "CREATE TABLE inline_scores (id TEXT PRIMARY KEY NOT NULL, rank INTEGER NOT NULL UNIQUE)",
        "INSERT INTO inline_scores (id, rank) VALUES ('a', 42), ('b', 0)",
    ])
    .await?;
    let (plan_inline, target_inline) =
        plan_column_type_change(&db_inline, "inline_scores", "rank", "REAL").await?;
    db_inline
        .schema()
        .apply_owned_migration(&plan_inline, approved_options())
        .await?;
    assert!(
        sqlx::query("INSERT INTO inline_scores (id, rank) VALUES ('dup', 42.0)")
            .execute(db_inline.pool())
            .await
            .is_err(),
        "inline UNIQUE constraint must stay enforced"
    );
    assert_no_temp_rebuild_tables(&db_inline).await?;
    clean_after_migration(&db_inline, &target_inline).await?;
    Ok(())
}

#[tokio::test]
async fn integer_primary_key_and_rowid_alias_to_real_remain_rejected() -> TestResult {
    for (case_name, create_ddl, insert_sql, column_name) in [
        (
            "inline_integer_pk",
            "CREATE TABLE items (id INTEGER PRIMARY KEY NOT NULL, label TEXT NOT NULL)",
            "INSERT INTO items (id, label) VALUES (42, 'kept')",
            "id",
        ),
        (
            "table_level_integer_pk",
            "CREATE TABLE items (id INTEGER NOT NULL, label TEXT NOT NULL, PRIMARY KEY (id))",
            "INSERT INTO items (id, label) VALUES (42, 'kept')",
            "id",
        ),
        (
            "composite_integer_pk",
            "CREATE TABLE items (id INTEGER NOT NULL, seq INTEGER NOT NULL, label TEXT NOT NULL, PRIMARY KEY (id, seq))",
            "INSERT INTO items (id, seq, label) VALUES (1, 42, 'kept')",
            "seq",
        ),
    ] {
        let db = setup(&[create_ddl, insert_sql]).await?;
        let before_ddl: String = sqlx::query_scalar(
            "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'items'",
        )
        .fetch_one(db.pool())
        .await?;

        let (plan, _) = plan_column_type_change(&db, "items", column_name, "REAL").await?;
        let err = db
            .schema()
            .apply_owned_migration(&plan, approved_options())
            .await
            .expect_err(&format!("{case_name} changing to REAL must be rejected"));
        assert_unsupported_capability(&err, case_name);

        let after_ddl: String = sqlx::query_scalar(
            "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'items'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(after_ddl, before_ddl, "DDL changed for {case_name}");
        assert_no_temp_rebuild_tables(&db).await?;
    }
    Ok(())
}

#[tokio::test]
async fn rollback_after_failed_rebuild_preserves_original_data_and_allows_retry_after_fix()
-> TestResult {
    let db = setup(&[
        "CREATE TABLE records (id TEXT PRIMARY KEY NOT NULL, amount INTEGER NOT NULL)",
        "INSERT INTO records (rowid, id, amount) VALUES \
         (11, 'ok', 42), \
         (22, 'too_large', 9007199254740993)",
    ])
    .await?;

    let original_ddl: String = sqlx::query_scalar(
        "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'records'",
    )
    .fetch_one(db.pool())
    .await?;

    let (plan, target) = plan_column_type_change(&db, "records", "amount", "REAL").await?;

    // First attempt fails closed because row 22 exceeds 2^53.
    let err = db
        .schema()
        .apply_owned_migration(&plan, approved_options())
        .await
        .expect_err("rebuild with lossy integer must roll back");
    assert_unsupported_capability(&err, "lossy integer rollback");

    let after_fail_ddl: String = sqlx::query_scalar(
        "SELECT sql FROM main.sqlite_master WHERE type = 'table' AND name = 'records'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(after_fail_ddl, original_ddl);
    assert_no_temp_rebuild_tables(&db).await?;

    // Verify no migration history row was recorded for the rolled-back attempt.
    let history_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM main.sqlite_master WHERE type = 'table' AND name = '__graphql_orm_migrations'",
    )
    .fetch_one(db.pool())
    .await?;
    if history_rows > 0 {
        let recorded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version = 'widen_column_type'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(recorded, 0);
    }

    // Once the lossy row is brought within the exact safe integer range, retry succeeds.
    sqlx::query("UPDATE records SET amount = 9007199254740992 WHERE id = 'too_large'")
        .execute(db.pool())
        .await?;

    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;

    let rows: Vec<(i64, String, String, f64)> =
        sqlx::query_as("SELECT rowid, id, typeof(amount), amount FROM records ORDER BY rowid")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![
            (11, "ok".into(), "real".into(), 42.0_f64),
            (
                22,
                "too_large".into(),
                "real".into(),
                9_007_199_254_740_992.0_f64,
            ),
        ]
    );
    assert_no_temp_rebuild_tables(&db).await?;
    clean_after_migration(&db, &target).await?;
    Ok(())
}

#[tokio::test]
async fn multiple_widened_columns_and_generated_column_dependency_fail_closed() -> TestResult {
    // Two widened columns in one migration: fails closed if either holds a lossy integer.
    let db = setup(&[
        "CREATE TABLE pair_metrics (id TEXT PRIMARY KEY NOT NULL, left_val INTEGER NOT NULL, right_val BIGINT NOT NULL)",
        "INSERT INTO pair_metrics (id, left_val, right_val) VALUES ('r1', 42, 9007199254740993)",
    ])
    .await?;

    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    let table = target
        .tables
        .iter_mut()
        .find(|t| t.table_name == "pair_metrics")
        .unwrap();
    for col in &mut table.columns {
        if col.name == "left_val" || col.name == "right_val" {
            col.sql_type = "REAL".into();
        }
    }
    let owned_target = OwnedSchemaModel::from(&target);
    let plan = db
        .schema()
        .plan_owned_migration(
            "widen_both",
            "widen two integer columns to REAL",
            &owned_target,
            &owned_table("pair_metrics"),
            PlanOptions::managed_tables_only(),
        )
        .await?;
    assert_destructive(&plan);

    let err = db
        .schema()
        .apply_owned_migration(&plan, approved_options())
        .await
        .expect_err("lossy integer in second widened column must fail closed");
    assert_unsupported_capability(&err, "multi-column lossy");
    assert_no_temp_rebuild_tables(&db).await?;

    // Fixing the second column allows both columns to widen together.
    sqlx::query("UPDATE pair_metrics SET right_val = -9007199254740992 WHERE id = 'r1'")
        .execute(db.pool())
        .await?;
    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;
    let row: (String, f64, String, f64) = sqlx::query_as(
        "SELECT typeof(left_val), left_val, typeof(right_val), right_val FROM pair_metrics WHERE id = 'r1'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(
        row,
        (
            "real".into(),
            42.0_f64,
            "real".into(),
            -9_007_199_254_740_992.0_f64
        )
    );
    clean_after_migration(&db, &target).await?;

    // A generated column whose output changes ('42!' -> '42.0!') stays under exact check
    // and causes the rebuild to fail closed.
    let db_gen = setup(&[
        "CREATE TABLE gen_metrics (id TEXT PRIMARY KEY NOT NULL, amount INTEGER NOT NULL, tag TEXT GENERATED ALWAYS AS (amount || '!') STORED)",
        "INSERT INTO gen_metrics (id, amount) VALUES ('r1', 42)",
    ])
    .await?;
    let (plan_gen, _) = plan_column_type_change(&db_gen, "gen_metrics", "amount", "REAL").await?;
    let err_gen = db_gen
        .schema()
        .apply_owned_migration(&plan_gen, approved_options())
        .await
        .expect_err("generated column whose rendered value changes must fail closed");
    assert_unsupported_capability(&err_gen, "generated column output drift");
    let tag: String = sqlx::query_scalar("SELECT tag FROM gen_metrics WHERE id = 'r1'")
        .fetch_one(db_gen.pool())
        .await?;
    assert_eq!(tag, "42!");
    assert_no_temp_rebuild_tables(&db_gen).await?;
    Ok(())
}

#[tokio::test]
async fn strict_table_integer_to_real_widening_enforces_safe_bound() -> TestResult {
    let db = setup(&[
        "CREATE TABLE strict_metrics (id TEXT PRIMARY KEY NOT NULL, amount INT NOT NULL) STRICT",
        "INSERT INTO strict_metrics (id, amount) VALUES ('ok', 42), ('edge', -9007199254740992)",
    ])
    .await?;

    let (plan, target) = plan_column_type_change(&db, "strict_metrics", "amount", "REAL").await?;
    assert_destructive(&plan);
    db.schema()
        .apply_owned_migration(&plan, approved_options())
        .await?;

    let rows: Vec<(String, String, f64)> =
        sqlx::query_as("SELECT id, typeof(amount), amount FROM strict_metrics ORDER BY id")
            .fetch_all(db.pool())
            .await?;
    assert_eq!(
        rows,
        vec![
            ("edge".into(), "real".into(), -9_007_199_254_740_992.0_f64),
            ("ok".into(), "real".into(), 42.0_f64),
        ]
    );
    assert_no_temp_rebuild_tables(&db).await?;
    clean_after_migration(&db, &target).await?;
    Ok(())
}
