#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
use graphql_orm::{graphql::orm::*, prelude::*};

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

async fn insert_orphan_row(pool: &sqlx::SqlitePool, sql: &str) -> graphql_orm::Result<()> {
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(pool)
        .await?;
    let result = sqlx::query(sql).execute(pool).await;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(pool)
        .await?;
    result?;
    Ok(())
}

/// An N-table (N = 4) SQLite rebuild migration alongside unrelated tables
/// (including an unrelated table with a pre-existing broken FK) scopes its
/// `PRAGMA main.foreign_key_check(...)` checks strictly to affected tables
/// (`mutated_tables ∪ incoming_fk_child_tables`) and does not scan unrelated
/// tables.
#[tokio::test]
async fn multi_table_rebuild_scopes_fk_checks_away_from_unrelated_broken_tables()
-> Result<(), Box<dyn std::error::Error>> {
    let db = setup(&[
        "CREATE TABLE alpha (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
        "CREATE TABLE beta (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
        "CREATE TABLE gamma (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
        "CREATE TABLE delta (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
        "CREATE TABLE alpha_child (id TEXT PRIMARY KEY NOT NULL, alpha_id TEXT NOT NULL REFERENCES alpha(id) ON DELETE RESTRICT)",
        "CREATE TABLE unrelated_parent (id TEXT PRIMARY KEY NOT NULL)",
        "CREATE TABLE unrelated_child (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL REFERENCES unrelated_parent(id))",
        "INSERT INTO alpha (rowid, id, a, b) VALUES (11, 'a1', 'k1', 'v1')",
        "INSERT INTO beta (rowid, id, a, b) VALUES (12, 'b1', 'k1', 'v1')",
        "INSERT INTO gamma (rowid, id, a, b) VALUES (13, 'g1', 'k1', 'v1')",
        "INSERT INTO delta (rowid, id, a, b) VALUES (14, 'd1', 'k1', 'v1')",
        "INSERT INTO alpha_child (id, alpha_id) VALUES ('c1', 'a1')",
        "INSERT INTO unrelated_parent (id) VALUES ('up1')",
    ])
    .await?;

    // Plant a pre-existing FK violation on a completely unrelated table.
    insert_orphan_row(
        db.pool(),
        "INSERT INTO unrelated_child (id, parent_id) VALUES ('uc_orphan', 'missing_parent')",
    )
    .await?;

    // Rebuild all 4 managed tables in one migration (3 composite-unique
    // rebuilds + 1 column-nullability DDL rebuild).
    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    for name in ["alpha", "beta", "gamma"] {
        let table = target
            .tables
            .iter_mut()
            .find(|t| t.table_name == name)
            .unwrap();
        table
            .composite_unique_indexes
            .push(vec!["a".into(), "b".into()]);
    }
    target
        .tables
        .iter_mut()
        .find(|t| t.table_name == "delta")
        .unwrap()
        .columns
        .iter_mut()
        .find(|c| c.name == "b")
        .unwrap()
        .nullable = true;

    let plan = db.schema().plan_migration(
        "rebuild-four-scoped",
        "rebuild four tables without scanning unrelated tables",
        &current,
        &target,
    )?;
    assert_eq!(
        plan.statements
            .iter()
            .filter(|sql| sql.starts_with("SELECT graphql_orm_rebuild_"))
            .count(),
        4,
        "expected 4 rebuild directives: {:?}",
        plan.statements
    );

    db.schema()
        .apply_migration(&plan, approved_options())
        .await?;

    // Verify all 4 tables preserved rows/rowids and new constraints are active.
    for (table, expected_rowid) in [
        ("alpha", 11_i64),
        ("beta", 12),
        ("gamma", 13),
        ("delta", 14),
    ] {
        let rowid: i64 = sqlx::query_scalar(&format!("SELECT rowid FROM {table}"))
            .fetch_one(db.pool())
            .await?;
        assert_eq!(rowid, expected_rowid);
    }
    assert!(
        sqlx::query("INSERT INTO alpha (id, a, b) VALUES ('a2', 'k1', 'v1')")
            .execute(db.pool())
            .await
            .is_err(),
        "composite unique must be enforced on rebuilt alpha"
    );
    let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(enabled, 1);

    // Also verify the owned migration path for an N = 4 rebuild alongside the
    // same unrelated broken-FK table.
    let current_owned = introspect_sqlite_schema(db.pool()).await?;
    let mut owned_target_model = current_owned.clone();
    owned_target_model.tables.retain(|t| {
        matches!(
            t.table_name.as_str(),
            "alpha" | "alpha_child" | "beta" | "gamma" | "delta"
        )
    });
    for table in &mut owned_target_model.tables {
        if let Some(col) = table.columns.iter_mut().find(|c| c.name == "a") {
            col.nullable = true;
        }
    }
    let owned_target = OwnedSchemaModel::from(&owned_target_model);
    let ownership = ManagedTableSet::new([
        "alpha".into(),
        "alpha_child".into(),
        "beta".into(),
        "gamma".into(),
        "delta".into(),
    ])?;
    let owned_plan = db
        .schema()
        .plan_owned_migration(
            "owned-rebuild-four-scoped",
            "owned four-table rebuild",
            &owned_target,
            &ownership,
            PlanOptions::strict(),
        )
        .await?;
    db.schema()
        .apply_owned_migration(&owned_plan, approved_options())
        .await?;

    let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(enabled, 1);
    Ok(())
}

/// Whenever any unrecognized / raw SQL statement executes while
/// `PRAGMA foreign_keys = OFF` is active, the executor must fail closed by
/// falling back to unscoped `PRAGMA main.foreign_key_check` and rolling back
/// cleanly on any violation (even on an unrelated table).
#[tokio::test]
async fn raw_sql_under_foreign_keys_off_falls_back_to_unscoped_fk_check() -> graphql_orm::Result<()>
{
    // 1. Direct raw DML under PRAGMA foreign_keys = OFF via MigrationRunner.
    let db = setup(&[
        "CREATE TABLE alpha (id TEXT PRIMARY KEY NOT NULL, note TEXT)",
        "CREATE TABLE unrelated_parent (id TEXT PRIMARY KEY NOT NULL)",
        "CREATE TABLE unrelated_child (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL REFERENCES unrelated_parent(id))",
        "INSERT INTO alpha (id, note) VALUES ('a1', 'before')",
        "INSERT INTO unrelated_parent (id) VALUES ('up1')",
    ])
    .await?;
    insert_orphan_row(
        db.pool(),
        "INSERT INTO unrelated_child (id, parent_id) VALUES ('uc1', 'missing')",
    )
    .await?;

    let migrations = [Migration {
        version: "raw-fk-off-1",
        description: "raw SQL under foreign_keys OFF",
        statements: &[
            "PRAGMA foreign_keys = OFF",
            "UPDATE alpha SET note = 'after' WHERE id = 'a1'",
            "PRAGMA foreign_keys = ON",
        ],
    }];
    let err = db
        .apply_migrations(&migrations)
        .await
        .expect_err("raw SQL under PRAGMA foreign_keys = OFF must fall back to unscoped check");
    assert!(
        err.to_string().contains("foreign_key_check failed"),
        "expected foreign_key_check failure, got: {err}"
    );
    let note: String = sqlx::query_scalar("SELECT note FROM alpha WHERE id = 'a1'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(note, "before", "failed raw SQL migration must roll back");
    let history: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version = 'raw-fk-off-1'",
    )
    .fetch_one(db.pool())
    .await?;
    assert_eq!(history, 0);

    // 2. Multi-statement smuggling after an otherwise recognized DDL statement
    //    must also fail closed to unscoped PRAGMA main.foreign_key_check.
    let smuggled = [Migration {
        version: "smuggled-fk-off-2",
        description: "multi-statement smuggling under foreign_keys OFF",
        statements: &[
            "PRAGMA foreign_keys = OFF",
            "ALTER TABLE alpha ADD COLUMN extra TEXT; UPDATE alpha SET note = 'smuggled'",
            "PRAGMA foreign_keys = ON",
        ],
    }];
    let err = db
        .apply_migrations(&smuggled)
        .await
        .expect_err("multi-statement SQL under PRAGMA foreign_keys = OFF must fail closed");
    assert!(
        err.to_string().contains("foreign_key_check failed"),
        "expected foreign_key_check failure, got: {err}"
    );
    let note: String = sqlx::query_scalar("SELECT note FROM alpha WHERE id = 'a1'")
        .fetch_one(db.pool())
        .await?;
    assert_eq!(note, "before");
    Ok(())
}

/// Pre-existing AND rebuild-induced FK violations on both a rebuilt table
/// (outgoing FK) and a non-rebuilt child table referencing a rebuilt table
/// (incoming FK) must still be caught and rolled back cleanly.
#[tokio::test]
async fn preexisting_and_rebuild_induced_fk_violations_on_affected_tables_roll_back()
-> graphql_orm::Result<()> {
    // Case A: Pre-existing outgoing FK violation on the rebuilt table itself.
    {
        let db = setup(&[
            "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL)",
            "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, parent_id TEXT NOT NULL REFERENCES parent(id))",
            "INSERT INTO parent (id) VALUES ('p1')",
        ])
        .await?;
        insert_orphan_row(
            db.pool(),
            "INSERT INTO child (id, a, b, parent_id) VALUES ('c1', 'x', 'y', 'missing_parent')",
        )
        .await?;

        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        target
            .tables
            .iter_mut()
            .find(|t| t.table_name == "child")
            .unwrap()
            .composite_unique_indexes
            .push(vec!["a".into(), "b".into()]);
        let plan = db.schema().plan_migration(
            "preexisting-outgoing",
            "rebuild child with preexisting broken outgoing FK",
            &current,
            &target,
        )?;
        let err = db
            .schema()
            .apply_migration(&plan, approved_options())
            .await
            .expect_err("pre-existing outgoing FK violation on rebuilt table must fail");
        assert!(
            err.to_string().contains("foreign_key_check failed"),
            "expected foreign_key_check failure, got: {err}"
        );
        let after = introspect_sqlite_schema(db.pool()).await?;
        assert!(
            after
                .tables
                .iter()
                .find(|t| t.table_name == "child")
                .unwrap()
                .composite_unique_indexes
                .is_empty(),
            "rebuilt table schema must be rolled back"
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM child")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(rows, 1);
        let history: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version = 'preexisting-outgoing'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(history, 0);
    }

    // Case B: Pre-existing incoming FK violation on a non-rebuilt child table
    // referencing the rebuilt parent table.
    {
        let db = setup(&[
            "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
            "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL REFERENCES parent(id))",
            "INSERT INTO parent (id, a, b) VALUES ('p1', 'x', 'y')",
        ])
        .await?;
        insert_orphan_row(
            db.pool(),
            "INSERT INTO child (id, parent_id) VALUES ('c_orphan', 'missing_parent')",
        )
        .await?;

        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        target
            .tables
            .iter_mut()
            .find(|t| t.table_name == "parent")
            .unwrap()
            .composite_unique_indexes
            .push(vec!["a".into(), "b".into()]);
        let plan = db.schema().plan_migration(
            "preexisting-incoming",
            "rebuild parent while non-rebuilt child has broken incoming FK",
            &current,
            &target,
        )?;
        let err = db
            .schema()
            .apply_migration(&plan, approved_options())
            .await
            .expect_err("pre-existing incoming FK violation on child table must fail");
        assert!(
            err.to_string().contains("foreign_key_check failed"),
            "expected foreign_key_check failure, got: {err}"
        );
        let after = introspect_sqlite_schema(db.pool()).await?;
        assert!(
            after
                .tables
                .iter()
                .find(|t| t.table_name == "parent")
                .unwrap()
                .composite_unique_indexes
                .is_empty(),
            "parent schema must be rolled back"
        );
        let history: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version = 'preexisting-incoming'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(history, 0);
    }

    // Case C: Rebuild-induced outgoing FK violation (adding a new FK to a
    // populated table that has an orphan row).
    {
        let db = setup(&[
            "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL)",
            "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL)",
            "INSERT INTO parent (id) VALUES ('p1')",
            "INSERT INTO child (id, parent_id) VALUES ('c1', 'missing_parent')",
        ])
        .await?;

        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        target
            .tables
            .iter_mut()
            .find(|t| t.table_name == "child")
            .unwrap()
            .foreign_keys
            .push(ForeignKeyModel::single(
                "parent_id",
                "parent",
                "id",
                false,
                DeletePolicy::Restrict,
            ));
        let plan = db.schema().plan_migration(
            "rebuild-induced-outgoing",
            "add FK to child with orphan row",
            &current,
            &target,
        )?;
        let err = db
            .schema()
            .apply_migration(&plan, approved_options())
            .await
            .expect_err("newly added FK violated by existing row must fail");
        assert!(
            err.to_string().contains("foreign_key_check failed"),
            "expected foreign_key_check failure, got: {err}"
        );
        let after = introspect_sqlite_schema(db.pool()).await?;
        assert!(
            after
                .tables
                .iter()
                .find(|t| t.table_name == "child")
                .unwrap()
                .foreign_keys
                .is_empty(),
            "failed FK addition must roll back"
        );
        let history: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM __graphql_orm_migrations WHERE version = 'rebuild-induced-outgoing'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(history, 0);
    }

    // Case D: DROP TABLE on a referenced parent under PRAGMA foreign_keys = OFF
    // must still detect the orphaned child table via scoped incoming-FK check.
    {
        let db = setup(&[
            "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL)",
            "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL REFERENCES parent(id))",
            "INSERT INTO parent (id) VALUES ('p1')",
            "INSERT INTO child (id, parent_id) VALUES ('c1', 'p1')",
        ])
        .await?;
        let err = db
            .apply_migrations(&[Migration {
                version: "drop-referenced-parent",
                description: "drop referenced parent under FK off",
                statements: &[
                    "PRAGMA foreign_keys = OFF",
                    "DROP TABLE parent",
                    "PRAGMA foreign_keys = ON",
                ],
            }])
            .await
            .expect_err("dropping a parent referenced by live child rows must fail");
        assert!(
            err.to_string().contains("foreign_key_check failed"),
            "expected foreign_key_check failure, got: {err}"
        );
        let parent_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'parent'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(parent_exists, 1, "DROP TABLE parent must roll back");
    }

    // Case E: DROP INDEX removing a unique index backing an incoming FK under
    // PRAGMA foreign_keys = OFF must include the index's owning table so the
    // referencing child table is verified and the transaction rolls back.
    {
        let db = setup(&[
            "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL, code TEXT NOT NULL)",
            "CREATE UNIQUE INDEX uq_parent_code ON parent(code)",
            "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, parent_code TEXT NOT NULL REFERENCES parent(code))",
            "INSERT INTO parent (id, code) VALUES ('p1', 'c1')",
            "INSERT INTO child (id, parent_code) VALUES ('ch1', 'c1')",
        ])
        .await?;
        let err = db
            .apply_migrations(&[Migration {
                version: "drop-fk-backing-index",
                description: "drop unique index backing incoming FK under FK off",
                statements: &[
                    "PRAGMA foreign_keys = OFF",
                    "DROP INDEX uq_parent_code",
                    "PRAGMA foreign_keys = ON",
                ],
            }])
            .await
            .expect_err("dropping a unique index backing an active incoming FK must fail");
        assert!(
            err.to_string().contains("foreign key mismatch")
                || err.to_string().contains("foreign_key_check failed"),
            "expected FK mismatch or foreign_key_check failure, got: {err}"
        );
        let idx_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'uq_parent_code'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(idx_exists, 1, "DROP INDEX uq_parent_code must roll back");
    }

    // Case F: CREATE UNIQUE INDEX activating a previously unenforceable foreign
    // key under PRAGMA foreign_keys = OFF must bring the parent table (and its
    // referencing child tables) into the check scope and roll back on orphaned
    // child rows.
    {
        let db = setup(&[
            "CREATE TABLE parent (id TEXT PRIMARY KEY NOT NULL, code TEXT NOT NULL)",
            "CREATE TABLE child (id TEXT PRIMARY KEY NOT NULL, parent_code TEXT NOT NULL REFERENCES parent(code))",
            "INSERT INTO parent (id, code) VALUES ('p1', 'c1')",
        ])
        .await?;
        insert_orphan_row(
            db.pool(),
            "INSERT INTO child (id, parent_code) VALUES ('ch_orphan', 'missing_code')",
        )
        .await?;
        let err = db
            .apply_migrations(&[Migration {
                version: "create-fk-backing-unique-index",
                description: "create unique index making incoming FK live under FK off",
                statements: &[
                    "PRAGMA foreign_keys = OFF",
                    "CREATE UNIQUE INDEX uq_parent_code ON parent(code)",
                    "PRAGMA foreign_keys = ON",
                ],
            }])
            .await
            .expect_err("creating a unique index that exposes orphaned child FK rows must fail");
        assert!(
            err.to_string().contains("foreign_key_check failed"),
            "expected foreign_key_check failure, got: {err}"
        );
        let idx_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'uq_parent_code'",
        )
        .fetch_one(db.pool())
        .await?;
        assert_eq!(
            idx_exists, 0,
            "CREATE UNIQUE INDEX uq_parent_code must roll back"
        );
    }

    Ok(())
}

/// Quoted, special-character, keyword, and mixed-case table names must be
/// properly escaped and matched case-insensitively in scoped
/// `PRAGMA main.foreign_key_check(...)` checks without SQL injection or syntax
/// errors.
#[tokio::test]
async fn quoted_special_char_and_mixed_case_tables_work_in_scoped_fk_checks()
-> graphql_orm::Result<()> {
    let db = setup(&[
        r#"CREATE TABLE "Parent ""Order"" Table" (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)"#,
        r#"CREATE TABLE "Child ""Select"" Ref" (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL REFERENCES "parent ""order"" table"(id))"#,
        "CREATE TABLE unrelated_parent (id TEXT PRIMARY KEY NOT NULL)",
        "CREATE TABLE unrelated_child (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT NOT NULL REFERENCES unrelated_parent(id))",
        r#"INSERT INTO "Parent ""Order"" Table" (rowid, id, a, b) VALUES (5, 'p1', 'k1', 'v1')"#,
        r#"INSERT INTO "Child ""Select"" Ref" (id, parent_id) VALUES ('c1', 'p1')"#,
    ])
    .await?;

    // Unrelated broken FK must not interfere with the quoted-table rebuild.
    insert_orphan_row(
        db.pool(),
        "INSERT INTO unrelated_child (id, parent_id) VALUES ('u1', 'missing')",
    )
    .await?;

    // 1. Valid rebuild of quoted/special-character parent table succeeds while
    //    `Child "Select" Ref` remains an unmanaged incoming-FK child table
    //    referencing the parent with mixed case.
    let current = introspect_sqlite_schema(db.pool()).await?;
    let mut target = current.clone();
    target
        .tables
        .retain(|t| t.table_name == r#"Parent "Order" Table"#);
    target.tables[0]
        .composite_unique_indexes
        .push(vec!["a".into(), "b".into()]);
    let plan = db.schema().plan_migration_with_options(
        "quoted-valid",
        "rebuild quoted special-character parent table",
        &current,
        &target,
        PlanOptions::managed_tables_only(),
    )?;
    db.schema()
        .apply_migration(&plan, approved_options())
        .await?;

    // 2. Now plant an orphan row in the mixed-case/quoted child table
    //    referencing the parent; a subsequent rebuild of the parent must catch
    //    the child table via case-insensitive incoming FK discovery and proper
    //    identifier quoting, then roll back cleanly.
    insert_orphan_row(
        db.pool(),
        r#"INSERT INTO "Child ""Select"" Ref" (id, parent_id) VALUES ('c_orphan', 'missing')"#,
    )
    .await?;

    let current2 = introspect_sqlite_schema(db.pool()).await?;
    let mut target2 = current2.clone();
    target2
        .tables
        .retain(|t| t.table_name == r#"Parent "Order" Table"#);
    target2.tables[0].composite_unique_indexes.clear();
    let plan2 = db.schema().plan_migration_with_options(
        "quoted-invalid",
        "rebuild quoted parent with broken quoted child",
        &current2,
        &target2,
        PlanOptions::managed_tables_only(),
    )?;
    let err = db
        .schema()
        .apply_migration(&plan2, approved_options())
        .await
        .expect_err("broken FK in quoted/mixed-case child table must be caught");
    assert!(
        err.to_string().contains("foreign_key_check failed"),
        "expected foreign_key_check failure, got: {err}"
    );
    let after = introspect_sqlite_schema(db.pool()).await?;
    assert_eq!(
        after
            .tables
            .iter()
            .find(|t| t.table_name == r#"Parent "Order" Table"#)
            .unwrap()
            .composite_unique_indexes,
        vec![vec!["a", "b"]],
        "failed rebuild of quoted parent must roll back"
    );

    // 3. Also test a rebuilt table with spaces, quotes, and SQL keywords that
    //    has a broken outgoing FK itself.
    let db_out = setup(&[
        r#"CREATE TABLE "Target ""Table""" (id TEXT PRIMARY KEY NOT NULL)"#,
        r#"CREATE TABLE "Select ""Child""" (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, target_id TEXT NOT NULL REFERENCES "Target ""Table"""(id))"#,
        r#"INSERT INTO "Target ""Table""" (id) VALUES ('t1')"#,
    ])
    .await?;
    insert_orphan_row(
        db_out.pool(),
        r#"INSERT INTO "Select ""Child""" (id, a, b, target_id) VALUES ('c1', 'x', 'y', 'missing')"#,
    )
    .await?;
    let current_out = introspect_sqlite_schema(db_out.pool()).await?;
    let mut target_out = current_out.clone();
    target_out
        .tables
        .iter_mut()
        .find(|t| t.table_name == r#"Select "Child""#)
        .unwrap()
        .composite_unique_indexes
        .push(vec!["a".into(), "b".into()]);
    let plan_out = db_out.schema().plan_migration_with_options(
        "quoted-outgoing-broken",
        "rebuild quoted child with broken outgoing FK",
        &current_out,
        &target_out,
        PlanOptions::managed_tables_only(),
    )?;
    let err_out = db_out
        .schema()
        .apply_migration(&plan_out, approved_options())
        .await
        .expect_err("broken outgoing FK on quoted rebuilt table must be caught");
    assert!(
        err_out.to_string().contains("foreign_key_check failed"),
        "expected foreign_key_check failure, got: {err_out}"
    );

    Ok(())
}
