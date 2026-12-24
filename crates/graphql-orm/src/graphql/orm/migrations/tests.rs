use super::diff::*;
use super::plan::*;
#[cfg(feature = "postgres")]
use super::postgres::postgres_retention_function_body_matches;
use super::preflight::*;
use super::render::*;
use crate::graphql::orm::core::*;
use crate::graphql::orm::dialect::DatabaseBackend;
use crate::graphql::orm::owned_schema::*;

mod search_helper_conflict_tests {
    use super::*;
    use crate::graphql::orm::{MigrationStep, SearchHelperTableConflict};

    fn create(table: &str, strategy: SearchIndexStrategy) -> MigrationStep {
        MigrationStep::CreateSearchIndex {
            table_name: table.to_owned(),
            index: SearchIndexModel {
                name: format!("idx_{}_search", table.len()),
                table_name: table.to_owned(),
                entity_name: table.to_owned(),
                primary_key: "id".into(),
                strategy,
                language: "english".into(),
                tokenizer: "unicode61".into(),
                min_token_len: 2,
                fallback_enabled: false,
                fields: Vec::new(),
                json_paths: Vec::new(),
                relations: Vec::new(),
                readiness_tracked: false,
            },
        }
    }

    /// Two base tables of one plan that need one helper table are refused
    /// with the typed conflict before anything is rendered or run (#528).
    #[test]
    fn a_plan_whose_search_helper_tables_collide_is_refused() {
        // `audit.logs` and `audit_logs` sanitize to the same helper name.
        for (backend, strategy, helper) in [
            (
                DatabaseBackend::Postgres,
                SearchIndexStrategy::PostgresTsvector,
                "__graphql_orm_search_audit_logs",
            ),
            (
                DatabaseBackend::Sqlite,
                SearchIndexStrategy::SqliteFts5,
                "__graphql_orm_fts_audit_logs",
            ),
            (
                DatabaseBackend::Sqlite,
                SearchIndexStrategy::FallbackTable,
                "__graphql_orm_search_audit_logs",
            ),
        ] {
            let steps = [
                create("audit.logs", strategy),
                create("audit_logs", strategy),
            ];
            let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
            let expected = SearchHelperTableConflict {
                helper_table: helper.into(),
                table: "audit_logs".into(),
                other_table: Some("audit.logs".into()),
            };
            assert_eq!(
                search_helper_collision(backend, &refs),
                Some(expected.clone()),
                "{backend:?}"
            );
            let error =
                validate_migration_step_capabilities(backend, steps.iter().map(StepRef::from))
                    .unwrap_err();
            assert_eq!(
                SearchHelperTableConflict::from_error(&error),
                Some(&expected)
            );
        }
        // Names that differ only in the case the backend ignores are one
        // helper table as well.
        for (backend, strategy) in [
            (
                DatabaseBackend::Postgres,
                SearchIndexStrategy::PostgresTsvector,
            ),
            (DatabaseBackend::Sqlite, SearchIndexStrategy::SqliteFts5),
        ] {
            let steps = [
                create("Audit-Logs", strategy),
                create("audit_logs", strategy),
            ];
            let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
            let conflict = search_helper_collision(backend, &refs).expect("one helper table");
            assert_eq!(conflict.table, "audit_logs", "{backend:?}");
            assert_eq!(conflict.other_table.as_deref(), Some("Audit-Logs"));
        }
        // Bare case variants are one base table on both backends. PostgreSQL
        // target declarations are rejected separately as typed table aliases,
        // rather than misclassified as two owners of a search helper.
        let steps = [
            create("Notes", SearchIndexStrategy::SqliteFts5),
            create("notes", SearchIndexStrategy::SqliteFts5),
        ];
        let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
        assert_eq!(
            search_helper_collision(DatabaseBackend::Sqlite, &refs),
            None
        );
        assert_eq!(
            search_helper_collision(DatabaseBackend::Postgres, &refs),
            None
        );
        assert!(table_identifier_conflict(DatabaseBackend::Postgres, ["Notes", "notes"]).is_some());
        assert!(
            table_identifier_conflict(DatabaseBackend::Postgres, ["\"Notes\"", "notes"]).is_none()
        );
        // A whole target is checked the same way as a plan's steps.
        let indexes =
            ["a-b", "a_b"].map(
                |table| match create(table, SearchIndexStrategy::SqliteFts5) {
                    MigrationStep::CreateSearchIndex { index, .. } => index,
                    _ => unreachable!(),
                },
            );
        assert_eq!(
            search_helper_collision_among(DatabaseBackend::Sqlite, &indexes)
                .map(|conflict| conflict.helper_table),
            Some("__graphql_orm_fts_a_b".to_owned())
        );
        // Distinct helper names, and one base table named twice, are fine.
        let steps = [
            create("audit_logs", SearchIndexStrategy::PostgresTsvector),
            create("audit_logs", SearchIndexStrategy::PostgresTsvector),
            create(&"t".repeat(43), SearchIndexStrategy::PostgresTsvector),
            create(
                &format!("{}_80383f974f22964f", "t".repeat(25)),
                SearchIndexStrategy::PostgresTsvector,
            ),
        ];
        let refs = steps.iter().map(StepRef::from).collect::<Vec<_>>();
        assert_eq!(
            search_helper_collision(DatabaseBackend::Postgres, &refs),
            None
        );
    }
}

mod sqlite_add_column_default_tests {
    use super::*;

    #[test]
    fn timestamp_catalog_equivalences_are_comparison_only_and_literal_sensitive() {
        use super::timestamp_default_for_comparison as compare;
        for (backend, catalog, expected) in [
            (
                DatabaseBackend::Postgres,
                r#"to_char((now() AT TIME ZONE 'UTC'::text), 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'::text)"#,
                crate::graphql::orm::dialect::implicit_timestamp_defaults(
                    DatabaseBackend::Postgres,
                )
                .unwrap()
                .1,
            ),
            (
                DatabaseBackend::Mssql,
                "(CONVERT([varchar](27),sysutcdatetime(),(126))+'Z')",
                crate::graphql::orm::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
                    .unwrap()
                    .1,
            ),
            (
                DatabaseBackend::Mssql,
                "(datediff_big(second,'1970-01-01',sysutcdatetime()))",
                crate::graphql::orm::dialect::implicit_timestamp_defaults(DatabaseBackend::Mssql)
                    .unwrap()
                    .0,
            ),
        ] {
            assert_eq!(compare(backend, catalog), expected);
            let different = catalog
                .replace("'UTC'", "'utc'")
                .replace("'Z'", "'z'")
                .replace("'1970-01-01'", "'2000-01-01'");
            assert_ne!(compare(backend, &different), expected);
        }
    }

    #[test]
    fn only_constant_defaults_are_added_in_place() {
        for constant in [
            "'plain'", "'it''s'", "''", "X'00ff'", "7", "-1.5", "NULL", "TRUE",
        ] {
            assert!(sqlite_constant_default(constant), "{constant}");
        }
        for expression in [
            "strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')",
            "(strftime('%s', 'now'))",
            "CURRENT_TIMESTAMP",
            "current_timestamp",
            "'a' || 'b'",
            "(1 + 1)",
        ] {
            assert!(!sqlite_constant_default(expression), "{expression}");
        }
    }

    #[test]
    fn single_step_rendering_marks_non_constant_sqlite_add_column() {
        let column = |default: &str| ColumnModel {
            name: "stamped".into(),
            sql_type: "TEXT".into(),
            spatial: None,
            nullable: false,
            is_primary_key: false,
            is_unique: false,
            default: Some(default.into()),
        };
        let step = |default: &str| MigrationStep::AddColumn {
            table_name: "notes".into(),
            column: column(default),
        };
        let now = "strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')";
        assert_eq!(
            render_migration_step(DatabaseBackend::Sqlite, &step(now)),
            vec![
                "-- sqlite requires table rebuild to add column stamped with a non-constant default to notes"
                    .to_string()
            ]
        );
        assert!(
            render_migration_step(DatabaseBackend::Sqlite, &step("'x'"))[0]
                .starts_with("ALTER TABLE notes ADD COLUMN")
        );
        assert!(
            render_migration_step(DatabaseBackend::Postgres, &step("CURRENT_TIMESTAMP"))[0]
                .starts_with("ALTER TABLE notes ADD COLUMN")
        );
    }
}

mod postgres_text_default_tests {
    use super::*;

    fn column(default: &str) -> ColumnModel {
        ColumnModel {
            name: "label".into(),
            sql_type: "TEXT".into(),
            spatial: None,
            nullable: false,
            is_primary_key: false,
            is_unique: false,
            default: Some(default.into()),
        }
    }

    #[test]
    fn legacy_text_timestamp_defaults_are_directionally_compatible_on_every_backend() {
        for backend in [
            DatabaseBackend::Sqlite,
            DatabaseBackend::Postgres,
            DatabaseBackend::Mssql,
        ] {
            let (epoch, text) =
                crate::graphql::orm::dialect::implicit_timestamp_defaults(backend).unwrap();
            let mut old = column(epoch);
            let mut new = column(text);
            if backend == DatabaseBackend::Mssql {
                old.sql_type = "NVARCHAR(MAX)".into();
                new.sql_type = "NVARCHAR(MAX)".into();
            }
            assert!(!column_changed_for_backend(backend, &old, &new));
            if backend == DatabaseBackend::Postgres {
                let mut deparsed = old.clone();
                deparsed.default = Some("((EXTRACT(epoch FROM now()))::bigint)::text".into());
                assert!(!column_changed_for_backend(backend, &deparsed, &new));
            }
            assert!(!column_changed_for_backend(backend, &new, &new));
            // No global equivalence, and no suppressing unrelated changes.
            assert!(column_changed_for_backend(backend, &new, &old));
            assert_ne!(
                crate::graphql::orm::dialect::canonicalize_column_default_expression(epoch),
                crate::graphql::orm::dialect::canonicalize_column_default_expression(text)
            );
            let mut unrelated = new.clone();
            unrelated.default = Some("'fixed'".into());
            assert!(column_changed_for_backend(backend, &old, &unrelated));
            old.sql_type = "BIGINT".into();
            new.sql_type = "BIGINT".into();
            assert!(column_changed_for_backend(backend, &old, &new));
        }
    }

    #[test]
    fn compares_complete_text_literals_without_changing_hash_inputs() {
        for (plain, deparsed) in [
            ("''", "''::text"),
            ("'O''Reilly'", "'O''Reilly'::text"),
            ("'雪🦀'", "'雪🦀'::text"),
            ("'x::text'", "'x::text'::text"),
            ("'line\n\tend'", "'line\n\tend'::text"),
            (r"'path\file'", r"E'path\\file'::text"),
            ("'quote'''", r"E'quote\''::text"),
        ] {
            let before = column(deparsed);
            let after = column(plain);
            assert!(!column_changed_for_backend(
                DatabaseBackend::Postgres,
                &before,
                &after
            ));
            assert!(!column_changed_for_backend(
                DatabaseBackend::Postgres,
                &after,
                &before
            ));
            assert!(column_changed_for_backend(
                DatabaseBackend::Sqlite,
                &before,
                &after
            ));
            assert_eq!(before.default.as_deref(), Some(deparsed));
            assert_eq!(after.default.as_deref(), Some(plain));
            assert_eq!(
                crate::graphql::orm::dialect::canonicalize_column_default_expression(deparsed),
                deparsed
            );
        }
    }

    #[test]
    fn preserves_different_values_types_and_unsupported_sql() {
        for expression in [
            "'other'::text",
            "'x'::varchar",
            "'x'::name",
            "'x'::text || ''",
            "lower('x')",
            "'x'::text::text",
            "'x",
            r"E'\x78'::text",
            r"E'\n'::text",
        ] {
            assert!(
                column_changed_for_backend(
                    DatabaseBackend::Postgres,
                    &column(expression),
                    &column("'x'")
                ),
                "{expression}"
            );
        }
        let mut nontext = column("'x'::text");
        nontext.sql_type = "VARCHAR".into();
        let mut target = nontext.clone();
        target.default = Some("'x'".into());
        assert!(column_changed_for_backend(
            DatabaseBackend::Postgres,
            &nontext,
            &target
        ));
        assert!(column_changed_for_backend(
            DatabaseBackend::Postgres,
            &column("'x::text'"),
            &column("'x'")
        ));
    }
}

mod backend_risk_regressions {
    use super::*;
    #[test]
    fn widening_respects_backend_value_domains() {
        for (backend, before, after) in [
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "VARCHAR(50)"),
            (DatabaseBackend::Mssql, "NVARCHAR(MAX)", "VARCHAR(MAX)"),
            // SQL Server `TEXT` and the standard `varchar` spellings are
            // code-page types, not Unicode ones.
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "TEXT"),
            (DatabaseBackend::Mssql, "NVARCHAR(MAX)", "TEXT"),
            (
                DatabaseBackend::Mssql,
                "NVARCHAR(20)",
                "CHARACTER VARYING(50)",
            ),
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "char varying(50)"),
            (DatabaseBackend::Mssql, "nvarchar(20)", "varchar(50)"),
            // A length-less type is one character wide on SQL Server.
            (DatabaseBackend::Mssql, "VARCHAR(20)", "VARCHAR"),
            (DatabaseBackend::Mssql, "VARCHAR(20)", "CHARACTER VARYING"),
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "NVARCHAR"),
            (DatabaseBackend::Mssql, "VARCHAR(20)", "CHAR"),
            (DatabaseBackend::Mssql, "NVARCHAR(20)", "NCHAR"),
            (DatabaseBackend::Mssql, "VARCHAR", "NVARCHAR(MAX)"),
            (DatabaseBackend::Mssql, "DECIMAL(20,4)", "DECIMAL"),
            (DatabaseBackend::Mssql, "BIGINT", "NUMERIC"),
            (DatabaseBackend::Sqlite, "INTEGER", "DOUBLE PRECISION"),
        ] {
            let column = |sql_type: &str| ColumnModel {
                name: "value".into(),
                sql_type: sql_type.into(),
                spatial: None,
                nullable: false,
                is_primary_key: false,
                is_unique: false,
                default: None,
            };
            let step = MigrationStep::AlterColumn {
                table_name: "records".into(),
                before: column(before),
                after: column(after),
            };
            assert_eq!(
                classify_migration_step_context(Some(backend), &StepRef::from(&step), None).0,
                MigrationRisk::Destructive,
                "{backend:?}: {before} -> {after}"
            );
        }
        // Code-page text into Unicode or a longer code-page type keeps every
        // value on SQL Server.
        for (before, after) in [
            ("VARCHAR(20)", "NVARCHAR(20)"),
            ("VARCHAR(20)", "NVARCHAR(MAX)"),
            ("VARCHAR(20)", "TEXT"),
            ("VARCHAR(20)", "CHARACTER VARYING(50)"),
            ("NVARCHAR(20)", "NVARCHAR(MAX)"),
        ] {
            assert!(
                lossless_type_widening(DatabaseBackend::Mssql, before, after),
                "{before} -> {after}"
            );
        }
        // PostgreSQL and SQLite text is Unicode, and a length-less varchar is
        // unlimited.
        for backend in [DatabaseBackend::Postgres, DatabaseBackend::Sqlite] {
            for (before, after) in [
                ("VARCHAR(20)", "VARCHAR"),
                ("VARCHAR(20)", "TEXT"),
                ("CHARACTER VARYING(20)", "VARCHAR(50)"),
            ] {
                assert!(
                    lossless_type_widening(backend, before, after),
                    "{backend:?}: {before} -> {after}"
                );
            }
        }
        assert!(lossless_type_widening(
            DatabaseBackend::Postgres,
            "DECIMAL(20,4)",
            "DECIMAL"
        ));
        assert!(lossless_type_widening(
            DatabaseBackend::Postgres,
            "BIGINT",
            "NUMERIC"
        ));
        assert!(lossless_type_widening(
            DatabaseBackend::Postgres,
            "INTEGER",
            "DOUBLE PRECISION"
        ));
    }

    #[test]
    fn postgres_search_metadata_ddl_escapes_backslashes_and_json_strings() {
        use crate::graphql::orm::{SearchFieldModel, SearchJsonPathModel, SearchWeight};

        let index = SearchIndexModel {
            name: "idx_notes".into(),
            table_name: "notes".into(),
            entity_name: "Note".into(),
            primary_key: "id".into(),
            strategy: SearchIndexStrategy::PostgresTsvector,
            language: "english".into(),
            tokenizer: "unicode61".into(),
            min_token_len: 2,
            fallback_enabled: false,
            readiness_tracked: false,
            fields: vec![SearchFieldModel {
                field_name: "body".into(),
                column_name: "body".into(),
                weight: SearchWeight::A,
                alias: Some(r#"a\b"c'd"#.into()),
                policy: Some(r#"notes\read"#.into()),
            }],
            json_paths: vec![SearchJsonPathModel {
                field_name: "payload".into(),
                column_name: "payload".into(),
                path: r#"$.a\b"#.into(),
                weight: SearchWeight::B,
                policy: None,
            }],
            relations: Vec::new(),
        };
        let config_json = search_index_config_json(&index);
        let parsed: serde_json::Value =
            serde_json::from_str(&config_json).expect("search config JSON must be valid JSON");
        assert_eq!(parsed["fields"][0]["alias"], r#"a\b"c'd"#);
        assert_eq!(parsed["fields"][0]["policy"], r#"notes\read"#);
        assert_eq!(parsed["json_paths"][0]["path"], r#"$.a\b"#);

        let statements = render_search_metadata_upsert(DatabaseBackend::Postgres, &index);
        assert_eq!(statements.len(), 2);
        let insert = &statements[1];
        assert!(
            insert.contains("E'{"),
            "PostgreSQL literal containing backslashes must use E'...' escape syntax: {insert}"
        );
        assert!(
            insert.contains("\\\\"),
            "PostgreSQL escape string must double backslashes: {insert}"
        );
    }

    #[test]
    fn sqlite_drop_search_index_uses_sqlite_string_literal() {
        let statements = render_drop_search_index_statement(
            DatabaseBackend::Sqlite,
            r"audit\notes'1",
            "idx_audit_notes",
        );
        let delete = statements.last().expect("delete metadata statement");
        assert!(
            delete.ends_with(r"WHERE table_name = 'audit\notes''1'"),
            "SQLite drop-search-index must use SQLite literal syntax without E'...' prefix: {delete}"
        );
        assert!(
            !delete.contains("E'"),
            "SQLite DDL must never emit PostgreSQL E'...' literals: {delete}"
        );
    }

    #[test]
    fn postgres_append_only_retention_ddl_escapes_literals_and_dollar_quotes() {
        let plain =
            render_append_only_statements(DatabaseBackend::Postgres, "gold_children", true, true);
        assert!(plain[2].contains("AS $$ BEGIN IF TG_OP = 'DELETE'"));
        assert!(plain[2].contains("= 'gold_children' THEN"));
        assert!(plain[5].starts_with("DO $graphql_orm$ "));
        assert!(plain[5].contains("'gold_children'::pg_catalog.regclass"));

        let tricky_table = r#"audit\logs$$$graphql_orm$'x"#;
        let statements =
            render_append_only_statements(DatabaseBackend::Postgres, tricky_table, true, true);
        let create_fn = &statements[2];
        assert!(
            create_fn.contains("AS $graphql_orm_0$ ") && create_fn.ends_with(" $graphql_orm_0$"),
            "function body containing $$ must switch away from $$ delimiter: {create_fn}"
        );
        assert!(
            create_fn.contains(r"= E'audit\\logs$$$graphql_orm$''x' THEN"),
            "retention entity literal must escape backslashes and single quotes: {create_fn}"
        );
        let owner_do = &statements[5];
        assert!(
            owner_do.starts_with("DO $graphql_orm_0$ ") && owner_do.ends_with(" $graphql_orm_0$"),
            "DO body containing $graphql_orm$ must switch away from $graphql_orm$ delimiter: {owner_do}"
        );
        assert!(
            owner_do.contains(r#"E'"audit\\logs$$$graphql_orm$''x"'::pg_catalog.regclass"#),
            "regclass literal must escape backslashes and single quotes: {owner_do}"
        );

        #[cfg(feature = "postgres")]
        {
            let body = create_fn
                .split_once("AS $graphql_orm_0$")
                .and_then(|(_, rest)| rest.strip_suffix("$graphql_orm_0$"))
                .expect("extract dollar-quoted body");
            assert!(
                postgres_retention_function_body_matches(body, tricky_table),
                "drift matcher must match escaped retention function body: {body}"
            );
        }
    }

    #[test]
    fn new_postgres_functions_are_create_only_and_maintenance_is_unchanged() {
        use crate::graphql::orm::owned_schema::OwnedTableModel;

        let model = |table_name: &str, retention_purge: bool| OwnedTableModel {
            entity_name: "events".into(),
            table_name: table_name.into(),
            primary_key: "id".into(),
            primary_keys: vec!["id".into()],
            default_sort: "id".into(),
            columns: vec![],
            indexes: vec![],
            composite_unique_indexes: vec![],
            foreign_keys: vec![],
            search_indexes: vec![],
            append_only: true,
            retention_purge,
            check_constraints: vec![],
        };
        for (backend, purge) in [
            (DatabaseBackend::Postgres, false),
            (DatabaseBackend::Postgres, true),
            (DatabaseBackend::Mssql, false),
        ] {
            let table = model("events", purge);
            let created =
                render_create_table_step(backend, &table.borrowed(), AppendOnlyRendering::Current);
            let maintained = render_append_only_statements(backend, "events", true, purge);
            if backend == DatabaseBackend::Postgres {
                assert_eq!(
                    created[1],
                    maintained[2].replacen("CREATE OR REPLACE", "CREATE", 1)
                );
                assert_eq!(created[2..], maintained[3..]);
                #[cfg(feature = "owned-planning-replay")]
                assert_eq!(
                    render_create_table_step(
                        backend,
                        &table.borrowed(),
                        AppendOnlyRendering::PinnedRecipe
                    )[1..],
                    maintained
                );
            } else {
                assert_eq!(created[1..], maintained);
            }
        }
        assert_eq!(
            render_append_only_statements(DatabaseBackend::Postgres, "events", true, false),
            [
                "DROP TRIGGER IF EXISTS graphql_orm_append_only_events ON events",
                "DROP FUNCTION IF EXISTS graphql_orm_append_only_events()",
                "CREATE OR REPLACE FUNCTION graphql_orm_append_only_events() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$ BEGIN RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'append-only entity'; END $$",
                "REVOKE ALL ON FUNCTION graphql_orm_append_only_events() FROM PUBLIC",
                "CREATE TRIGGER graphql_orm_append_only_events BEFORE UPDATE OR DELETE ON events FOR EACH ROW EXECUTE FUNCTION graphql_orm_append_only_events()",
                "DO $graphql_orm$ DECLARE target_owner pg_catalog.name; BEGIN SELECT pg_catalog.pg_get_userbyid(c.relowner) INTO target_owner FROM pg_catalog.pg_class c WHERE c.oid OPERATOR(pg_catalog.=) 'events'::pg_catalog.regclass::pg_catalog.oid; EXECUTE pg_catalog.format('ALTER FUNCTION graphql_orm_append_only_events() OWNER TO %I', target_owner); END $graphql_orm$",
            ]
        );
        assert_eq!(
            render_append_only_statements(DatabaseBackend::Mssql, "events", true, false),
            [
                "CREATE OR ALTER TRIGGER [dbo].[graphql_orm_append_only_9caf750d50f795b54f2cf8618cc5b3f8] ON [dbo].[events] AFTER UPDATE, DELETE AS BEGIN SET NOCOUNT ON; THROW 50000, N'append-only entity', 1; END"
            ]
        );
    }

    #[test]
    fn opaque_index_replacements_respect_backend_identifier_rules() {
        use crate::graphql::orm::core::OpaqueIndexReplacements;

        let default = OpaqueIndexReplacements::default();
        assert!(default.is_empty());
        assert!(!default.allows(
            DatabaseBackend::Sqlite,
            "requests",
            "idx_requests_pending_expiry"
        ));

        let sqlite_replacements =
            OpaqueIndexReplacements::new().allow("Requests", "[IDX_Requests_Pending_Expiry]");
        assert!(!sqlite_replacements.is_empty());
        assert!(sqlite_replacements.allows(
            DatabaseBackend::Sqlite,
            "requests",
            "idx_requests_pending_expiry"
        ));
        assert!(sqlite_replacements.allows(
            DatabaseBackend::Sqlite,
            "\"requests\"",
            "`idx_requests_pending_expiry`"
        ));
        assert!(!sqlite_replacements.allows(DatabaseBackend::Sqlite, "requests", "idx_other"));

        let pg_replacements = OpaqueIndexReplacements::new()
            .allow("public.Requests", "IDX_Pending")
            .allow("\"MixedTable\"", "\"MixedIdx\"");
        assert!(pg_replacements.allows(
            DatabaseBackend::Postgres,
            "public.requests",
            "idx_pending"
        ));
        assert!(pg_replacements.allows(
            DatabaseBackend::Postgres,
            "\"MixedTable\"",
            "\"MixedIdx\""
        ));
        assert!(!pg_replacements.allows(DatabaseBackend::Postgres, "mixedtable", "mixedidx"));
        assert!(!pg_replacements.allows(DatabaseBackend::Postgres, "requests", "idx_pending"));

        let mssql_replacements = OpaqueIndexReplacements::new()
            .allow("[dbo].[requests]", "[idx_requests_pending_expiry]");
        assert!(mssql_replacements.allows(
            DatabaseBackend::Mssql,
            "requests",
            "idx_requests_pending_expiry"
        ));
        assert!(mssql_replacements.allows(
            DatabaseBackend::Mssql,
            "dbo.requests",
            "idx_requests_pending_expiry"
        ));
        assert!(!mssql_replacements.allows(
            DatabaseBackend::Mssql,
            "Requests",
            "idx_requests_pending_expiry"
        ));
    }
}
