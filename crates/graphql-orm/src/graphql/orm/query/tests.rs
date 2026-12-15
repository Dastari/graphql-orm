mod grouped_aggregate_tests {
    use super::super::aggregate::{
        AggregateExpression, GroupedAggregateSqlQuery, SupportedAggregateOperator,
        aggregate_operator_name, render_grouped_aggregate_query,
        render_grouped_aggregate_query_page,
    };
    use super::super::render::render_write_decision_select_query;
    use super::super::*;
    use crate::graphql::orm::core::SqlValue;
    use crate::graphql::orm::dialect::{DatabaseBackend, SqlDialect};

    const OPERATORS: &[crate::graphql::orm::GraphqlAggregateOperator] = &[
        crate::graphql::orm::GraphqlAggregateOperator::Count,
        crate::graphql::orm::GraphqlAggregateOperator::Min,
        crate::graphql::orm::GraphqlAggregateOperator::Max,
        crate::graphql::orm::GraphqlAggregateOperator::Sum,
    ];

    /// Every operator of this version is supported and keeps its canonical
    /// name; an unsupported one is refused where metrics are added (#511).
    #[test]
    fn every_known_aggregate_operator_is_supported() {
        for (operator, name) in OPERATORS.iter().zip(["COUNT", "MIN", "MAX", "SUM"]) {
            let supported = SupportedAggregateOperator::new(*operator).unwrap();
            assert_eq!(supported.sql(), name);
            assert_eq!(supported.public(), *operator);
            assert_eq!(aggregate_operator_name(*operator), name);
        }
    }

    fn field(name: &'static str, kind: AggregateFieldKind) -> AggregateFieldRef {
        AggregateFieldRef::generated(name, name, name, kind, false, true, OPERATORS)
    }

    #[test]
    fn postgres_page_comparisons_bind_ascii_folded_boundaries_and_exact_groups() {
        let query = GroupedAggregateSqlQuery {
            table: "history",
            groups: vec![field("event", AggregateFieldKind::Text)],
            metrics: vec![],
            filter: Some(FilterExpression::trusted_fragment(
                "tenant = ?",
                vec![SqlValue::String("alpha".into())],
            )),
            group_limit: 101,
        };
        let cursor = AggregateGroupCursor {
            format_version: 1,
            fingerprint: "a".repeat(64),
            key: Some("Event".into()),
        };
        let rendered = render_grouped_aggregate_query_page(
            DatabaseBackend::Postgres,
            &query,
            Some((AggregateGroupOrder::SqliteNoCase, Some(&cursor))),
        );
        assert!(
            rendered
                .sql
                .contains("GROUP BY CAST(\"event\" AS TEXT) COLLATE pg_catalog.\"C\" HAVING")
        );
        assert!(!rendered.sql.contains("NOCASE"));
        assert!(!rendered.sql.contains("lower("));
        assert!(rendered.sql.contains("translate(($2)::pg_catalog.text"));
        assert!(rendered.sql.contains("translate(($3)::pg_catalog.text"));
        assert!(rendered.sql.contains(" > $4"));
        assert_eq!(rendered.values.len(), 4);
        assert!(rendered.sql.ends_with("LIMIT 101"));
    }

    #[test]
    fn sql_server_aggregate_text_is_lossless() {
        let query = GroupedAggregateSqlQuery {
            table: "history",
            groups: vec![
                field("ratio", AggregateFieldKind::Floating),
                field("recorded_at", AggregateFieldKind::Text),
                field("attempt", AggregateFieldKind::Integral),
            ],
            metrics: vec![AggregateExpression {
                operator: SupportedAggregateOperator::Max,
                field: Some(field("note", AggregateFieldKind::Text)),
            }],
            filter: None,
            group_limit: 10,
        };
        let sql = render_grouped_aggregate_query(DatabaseBackend::Mssql, &query).sql;
        // 17 significant digits, not the default six (`1e+006`).
        assert!(
            sql.contains("CONVERT(NVARCHAR(40), CAST([ratio] AS FLOAT), 3) AS __gom_group_000"),
            "{sql}"
        );
        // ISO 8601 with seconds, not `Nov  9 2026 12:34PM`, and no 4,000 cut.
        assert!(
            sql.contains("CONVERT(NVARCHAR(MAX), [recorded_at], 126) AS __gom_group_001"),
            "{sql}"
        );
        assert!(
            sql.contains("CAST([attempt] AS NVARCHAR(4000)) AS __gom_group_002"),
            "{sql}"
        );
        assert!(
            sql.contains("CONVERT(NVARCHAR(MAX), MAX([note]), 126) AS __gom_metric_000"),
            "{sql}"
        );
        // Other backends keep their text cast.
        let sqlite = render_grouped_aggregate_query(DatabaseBackend::Sqlite, &query).sql;
        assert!(
            sqlite.contains("CAST(\"ratio\" AS TEXT) AS __gom_group_000"),
            "{sqlite}"
        );
    }

    #[test]
    fn a_zero_limit_renders_an_empty_page_on_every_dialect() {
        let query = |limit| SelectQuery {
            table: "work_records",
            columns: vec!["id".to_string()],
            filter: Some(FilterExpression::trusted_fragment(
                "owner_id = ?",
                vec![SqlValue::Int(7)],
            )),
            sorts: vec![SortExpression {
                clause: "id ASC".to_string(),
                values: Vec::new(),
            }],
            pagination: Some(PaginationRequest { limit, offset: 20 }),
            count_only: false,
        };
        // SQL Server rejects `FETCH NEXT 0 ROWS ONLY`.
        let mssql = render_select_query(DatabaseBackend::Mssql, &query(Some(0)));
        assert_eq!(
            mssql.sql,
            "SELECT TOP (0) id FROM work_records WHERE owner_id = @P1 ORDER BY id ASC"
        );
        assert_eq!(mssql.values.len(), 1);
        let negative = render_select_query(DatabaseBackend::Mssql, &query(Some(-3)));
        assert_eq!(negative.sql, mssql.sql);
        assert!(
            render_select_query(DatabaseBackend::Mssql, &query(Some(5)))
                .sql
                .ends_with("ORDER BY id ASC OFFSET 20 ROWS FETCH NEXT 5 ROWS ONLY")
        );
        for dialect in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
            assert!(
                render_select_query(dialect, &query(Some(0)))
                    .sql
                    .ends_with("LIMIT 0 OFFSET 20")
            );
        }
        // The dialect clause itself is never the rejected form.
        for (limit, offset) in [(0, 0), (0, 40), (-1, 5)] {
            let clause = DatabaseBackend::Mssql.render_pagination(Some(limit), offset);
            assert!(!clause.contains("FETCH NEXT 0 "), "{clause}");
            assert!(!clause.contains("FETCH NEXT -"), "{clause}");
        }
    }

    #[test]
    fn like_patterns_escape_sql_server_bracket_classes() {
        // Unescaped, `[draft]` matches any one of d, r, a, f, t on SQL Server.
        assert_eq!(contains_like_pattern("[draft]"), r"%\[draft]%");
        assert_eq!(starts_with_like_pattern("a[b"), r"a\[b%");
        assert_eq!(ends_with_like_pattern(r"50%_[\"), r"%50\%\_\[\\");
        for dialect in [
            DatabaseBackend::Mssql,
            DatabaseBackend::Sqlite,
            DatabaseBackend::Postgres,
        ] {
            assert!(dialect.ci_like("c", "?").ends_with(r"ESCAPE '\'"));
        }
    }

    /// The statement rendered at run time, for denied columns, matches the
    /// generated one.
    #[test]
    fn sql_server_upsert_compares_bound_keys_with_their_placeholders() {
        let render = |dialect, bound: &[&str]| {
            super::super::render::render_numbered_upsert_sql(
                dialect,
                "items",
                &["[id]", "[state]", "[region]", "[code]"],
                &["?", "N'OPEN'", "?", "?"],
                &["region", "code", "state"],
                bound,
                &["[id]"],
                None,
                None,
            )
        };
        let sql = render(DatabaseBackend::Mssql, &["code", "state"]);
        assert!(
            sql.starts_with(
                "SELECT @P1 AS [id], N'OPEN' AS [state], @P2 AS [region], @P3 AS [code],"
            ),
            "{sql}"
        );
        assert!(
            sql.contains(
                "WHERE target.[region] = source.[region] AND target.[code] = @P3 AND target.[state] = N'OPEN';"
            ),
            "{sql}"
        );
        assert!(!sql.contains('?') && !sql.contains("@P4"), "{sql}");
        for dialect in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
            let unbound = render(dialect, &[]);
            assert_eq!(render(dialect, &["code"]), unbound);
            // As before: rendered with `?`, then normalized.
            let sql = render_upsert_sql(
                dialect,
                "items",
                &["[id]", "[state]", "[region]", "[code]"],
                &["?", "N'OPEN'", "?", "?"],
                &["region", "code", "state"],
                &["[id]"],
                false,
            );
            assert_eq!(unbound, dialect.normalize_sql(&sql, 1));
        }
    }

    #[test]
    fn sql_server_upsert_is_one_atomic_batch() {
        let sql = render_upsert_sql(
            DatabaseBackend::Mssql,
            "settings",
            &["id", "value"],
            &["@P1", "@P2"],
            &["id"],
            &["value"],
            false,
        );
        let position = |needle: &str| {
            sql.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {sql}"))
        };
        let outer = "(SELECT TOP (1) [__graphql_orm_upsert_outer] FROM #graphql_orm_upsert_source)";
        let begin = position(&format!("IF {outer} = 0 BEGIN TRANSACTION;"));
        let update = position("UPDATE target WITH (UPDLOCK, HOLDLOCK)");
        let insert = position("IF @@ROWCOUNT = 0 BEGIN INSERT INTO [settings]");
        let commit = position(&format!("IF {outer} = 0 COMMIT TRANSACTION;"));
        let rollback = position(&format!(
            "IF {outer} = 0 AND @@TRANCOUNT > 0 ROLLBACK TRANSACTION;"
        ));
        // Both statements run inside one transaction, and a failed update
        // leaves the TRY block before the insert.
        assert!(position("BEGIN TRY") < begin && begin < update, "{sql}");
        assert!(update < insert && insert < commit, "{sql}");
        assert!(
            commit < position("END TRY") && position("BEGIN CATCH") < rollback,
            "{sql}"
        );
        assert!(rollback < position("THROW;"), "{sql}");
        // Cleanup only touches the source table while it still exists, and
        // nothing stands between a missing table and the rethrow.
        let guard =
            position("IF OBJECT_ID(N'tempdb..#graphql_orm_upsert_source') IS NOT NULL BEGIN");
        assert!(position("BEGIN CATCH") < guard && guard < rollback, "{sql}");
        assert!(
            sql.contains(
                "IF XACT_STATE() <> -1 DROP TABLE #graphql_orm_upsert_source; END; THROW;"
            ),
            "{sql}"
        );
        // A caller's transaction is never committed or rolled back by the
        // batch, and the batch declares no variable.
        assert!(
            sql.contains("@@TRANCOUNT AS [__graphql_orm_upsert_outer]"),
            "{sql}"
        );
        assert!(!sql.contains("DECLARE"), "{sql}");
        // The other dialects keep their single-statement upsert.
        let sqlite = render_upsert_sql(
            DatabaseBackend::Sqlite,
            "settings",
            &["id", "value"],
            &["?", "?"],
            &["id"],
            &["value"],
            false,
        );
        assert!(sqlite.starts_with("INSERT INTO \"settings\""), "{sqlite}");
        assert!(!sqlite.contains("TRANSACTION"));
    }

    #[test]
    fn write_decision_selects_use_backend_specific_locks() {
        let query = SelectQuery {
            table: "work_records",
            columns: vec!["id".to_string(), "owner_id".to_string()],
            filter: None,
            sorts: vec![SortExpression {
                clause: "id ASC".to_string(),
                values: Vec::new(),
            }],
            pagination: Some(PaginationRequest {
                limit: Some(10),
                offset: 0,
            }),
            count_only: false,
        };

        let sqlite = render_write_decision_select_query(DatabaseBackend::Sqlite, &query);
        let postgres = render_write_decision_select_query(DatabaseBackend::Postgres, &query);
        let mssql = render_write_decision_select_query(DatabaseBackend::Mssql, &query);

        assert!(!sqlite.sql.contains("FOR UPDATE"));
        assert!(!sqlite.sql.contains("UPDLOCK"));
        assert!(postgres.sql.ends_with("LIMIT 10 FOR UPDATE"));
        assert!(
            mssql
                .sql
                .contains("FROM work_records WITH (UPDLOCK, HOLDLOCK)")
        );
    }

    #[test]
    fn grouped_renderer_widens_integral_sum_and_limits_groups() {
        let query = GroupedAggregateSqlQuery {
            table: "work_records",
            groups: vec![field("team", AggregateFieldKind::Text)],
            metrics: vec![AggregateExpression {
                operator: SupportedAggregateOperator::Sum,
                field: Some(field("units", AggregateFieldKind::Integral)),
            }],
            filter: None,
            group_limit: 25,
        };
        let sqlite = render_grouped_aggregate_query(DatabaseBackend::Sqlite, &query);
        let postgres = render_grouped_aggregate_query(DatabaseBackend::Postgres, &query);
        let mssql = render_grouped_aggregate_query(DatabaseBackend::Mssql, &query);
        assert!(sqlite.sql.contains("SUM(\"units\")"));
        assert!(postgres.sql.contains("NUMERIC(38,0)"));
        assert!(mssql.sql.contains("DECIMAL(38,0)"));
        assert!(sqlite.sql.ends_with("LIMIT 25"));
        assert!(mssql.sql.ends_with("OFFSET 0 ROWS FETCH NEXT 25 ROWS ONLY"));
    }

    #[test]
    fn grouped_renderer_uses_collision_free_aliases_and_explicit_null_ordering() {
        let query = GroupedAggregateSqlQuery {
            table: "work_records",
            groups: vec![
                field("team", AggregateFieldKind::Text),
                field("category", AggregateFieldKind::Text),
            ],
            metrics: vec![
                AggregateExpression {
                    operator: SupportedAggregateOperator::Count,
                    field: None,
                },
                AggregateExpression {
                    operator: SupportedAggregateOperator::Max,
                    field: Some(field("units", AggregateFieldKind::Integral)),
                },
            ],
            filter: None,
            group_limit: 10,
        };
        let rendered = render_grouped_aggregate_query(DatabaseBackend::Postgres, &query);
        assert!(rendered.sql.contains("__gom_group_000"));
        assert!(rendered.sql.contains("__gom_group_001"));
        assert!(rendered.sql.contains("__gom_metric_000"));
        assert!(rendered.sql.contains("__gom_metric_001"));
        assert!(
            rendered
                .sql
                .contains("CASE WHEN \"team\" IS NULL THEN 0 ELSE 1 END ASC")
        );
    }
}

mod visible_row_scan_tests {
    use super::super::*;
    use crate::graphql::orm::dialect::{DatabaseBackend, SqlDialect};

    #[test]
    fn postgres_sort_projection_admits_only_unqualified_physical_columns() {
        let columns = ["id", r#""Mixed.Case""#, r#""odd""name""#];
        for clause in [
            "id DESC NULLS LAST",
            r#""Mixed.Case" ASC NULLS LAST, "odd""name" DESC"#,
        ] {
            assert!(
                postgres_sort_uses_projected_columns(clause, &columns),
                "{clause}"
            );
        }
        for clause in [
            "records.id ASC",
            "public.records.id",
            "lower(id)",
            "id /* comment */ DESC",
            "id DESC -- comment",
            r#""mixed.case" ASC"#,
            "missing NULLS LAST",
        ] {
            assert!(
                !postgres_sort_uses_projected_columns(clause, &columns),
                "{clause}"
            );
        }
    }

    #[test]
    fn key_tiebreak_needs_a_direct_key_term() {
        // A direct key term, in any quoting, qualification or direction.
        for clause in [
            "id ASC",
            "\"id\" DESC",
            "[id] ASC",
            "`id`",
            "t.\"id\" DESC NULLS LAST",
            "rank ASC, id ASC",
            "\"rank\" desc, \"id\" asc",
        ] {
            assert!(
                sort_clause_orders_by_column(DatabaseBackend::Sqlite, clause, "id"),
                "{clause}"
            );
            assert!(
                sort_clause_orders_by_column(DatabaseBackend::Sqlite, clause, "\"id\""),
                "{clause}"
            );
        }
        // Expressions that only mention the key do not order by it.
        for clause in [
            "CASE WHEN id > 0 THEN 0 ELSE 1 END ASC",
            "LOWER(id) ASC",
            "id + 1 ASC",
            "COALESCE(label, id) DESC",
            "CASE WHEN rank IN (1, 2) THEN id END ASC, rank ASC",
            "'id' ASC",
            "grid ASC",
        ] {
            assert!(
                !sort_clause_orders_by_column(DatabaseBackend::Sqlite, clause, "id"),
                "{clause}"
            );
        }
    }

    #[test]
    fn qualified_key_terms_allow_spaces_quotes_and_brackets() {
        // SQLite, PostgreSQL and SQL Server spellings of a qualified key term.
        for clause in [
            "page_rows . id DESC",
            "page_rows.id DESC",
            "main . page_rows . id ASC",
            "\"page_rows\" . \"id\" DESC",
            "\"public\".\"page_rows\".\"id\"",
            "[dbo] . [page_rows] . [id] DESC",
            "[page_rows].[id ] ASC",
            "rank ASC, page_rows . id DESC",
        ] {
            assert!(
                sort_clause_orders_by_column(DatabaseBackend::Sqlite, clause, "id"),
                "{clause}"
            );
        }
        // Quoted names keep their exact text and escapes.
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            "\"odd\"\"key\" ASC",
            "odd\"key"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Mssql,
            "[odd]]key] ASC",
            "odd]key"
        ));
        assert!(!sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            "\"id \" ASC",
            "id"
        ));
        // Expressions stay expressions, however they are spaced.
        for clause in [
            "page_rows . id + 1 DESC",
            "page_rows . LOWER(id) ASC",
            "page_rows . . id ASC",
            ". id ASC",
            "page_rows . ASC",
            "\"page_rows\" . \"id ASC",
        ] {
            assert!(
                !sort_clause_orders_by_column(DatabaseBackend::Sqlite, clause, "id"),
                "{clause}"
            );
        }
    }

    #[test]
    fn text_only_sorts_keep_commas_inside_escaped_identifiers() {
        for (dialect, clause, identifier) in [
            (
                DatabaseBackend::Mssql,
                "[a]],[parent_id] DESC, [id]",
                "[a]],[parent_id]",
            ),
            (
                DatabaseBackend::Sqlite,
                r#""a"",""parent_id" DESC, "id""#,
                r#""a"",""parent_id""#,
            ),
        ] {
            assert!(sort_clause_orders_by_column(dialect, clause, identifier));
            assert!(sort_clause_orders_by_column(dialect, clause, "id"));
            assert!(!sort_clause_orders_by_column(dialect, clause, "parent_id"));
        }
    }

    #[test]
    fn composite_keys_and_nullable_sort_columns_keep_missing_key_terms() {
        // One component of a composite key present: only the other is missing.
        let clause = "\"tenant\" ASC";
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            clause,
            "tenant"
        ));
        assert!(!sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            clause,
            "id"
        ));
        // A nullable sort column orders by itself, not by the key.
        let clause = "\"label\" ASC NULLS FIRST";
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            clause,
            "label"
        ));
        assert!(!sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            clause,
            "id"
        ));
    }

    #[test]
    fn sort_and_identifier_parsing_handles_qualified_and_escaped_names() {
        // Qualified column arguments must match their trailing column name, not get corrupted.
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "\"t\".\"id\" ASC",
            "\"t\".\"id\""
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "id DESC",
            "\"t\".\"id\""
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Mssql,
            "[dbo].[t].[id] ASC",
            "[dbo].[t].[id]"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Mssql,
            "[dbo].[t].[id ] ASC",
            "[dbo].[t].[id ]"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "\"odd\"\"key\" ASC",
            "\"odd\"\"key\""
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Mssql,
            "[odd]]key] ASC",
            "[odd]]key]"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Sqlite,
            "`odd``key` ASC",
            "`odd``key`"
        ));

        // Escaped SQL Server brackets and double quotes containing commas must not split terms.
        assert_eq!(
            split_sort_terms("[a]],b] ASC, \"c\"\",d\" DESC NULLS  LAST, [e] ASC"),
            vec!["[a]],b] ASC", " \"c\"\",d\" DESC NULLS  LAST", " [e] ASC"]
        );
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Mssql,
            "[a]],b] ASC, c DESC",
            "a],b"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Mssql,
            "[a]],b] ASC, c DESC",
            "[a]],b]"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "\"c\"\",d\" DESC NULLS  LAST",
            "\"c\"\",d\""
        ));
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Mssql,
                "[a]],b] ASC, c DESC, c ASC",
                &[SortExpression::unbound("[a]],b] DESC".to_owned())],
            ),
            Some("c DESC".to_owned())
        );
    }

    #[test]
    fn sort_terms_not_ordered_by_dedups_columns_containing_dots_or_quotes() {
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Mssql,
                "[a.b] DESC",
                &[SortExpression::unbound("[a.b] ASC".to_owned())],
            ),
            None
        );
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Mssql,
                "[\"q\"] DESC",
                &[SortExpression::unbound("[\"q\"] ASC".to_owned())],
            ),
            None
        );
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Postgres,
                "\"a.b\" DESC, \"c\" ASC",
                &[SortExpression::unbound("\"a.b\" ASC".to_owned())],
            ),
            Some("\"c\" ASC".to_owned())
        );
        // Case-insensitive dedup for dotted/quoted identifiers on MSSQL & SQLite,
        // and case-sensitive preservation for quoted identifiers on PostgreSQL.
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Mssql,
                "[A.B] DESC, [Owner_Id] DESC, [rank] ASC",
                &[
                    SortExpression::unbound("[a.b] ASC".to_owned()),
                    SortExpression::unbound("[owner_id] ASC".to_owned()),
                ],
            ),
            Some("[rank] ASC".to_owned())
        );
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Sqlite,
                "\"Owner_Id\" DESC, \"rank\" ASC",
                &[SortExpression::unbound("\"owner_id\" ASC".to_owned())],
            ),
            Some("\"rank\" ASC".to_owned())
        );
        assert_eq!(
            sort_terms_not_ordered_by(
                DatabaseBackend::Postgres,
                "Owner_Id DESC, \"OwnerId\" DESC, \"ownerid\" ASC",
                &[
                    SortExpression::unbound("owner_id ASC".to_owned()),
                    SortExpression::unbound("\"ownerid\" DESC".to_owned()),
                ],
            ),
            Some("\"OwnerId\" DESC".to_owned())
        );
        assert!(!sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "\"OwnerId\" DESC",
            "OwnerId"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "OwnerId DESC",
            "ownerid"
        ));
        assert!(sort_clause_orders_by_column(
            DatabaseBackend::Postgres,
            "\"Order\" DESC",
            "Order"
        ));
    }

    #[test]
    fn an_unlimited_offset_renders_on_every_dialect() {
        assert_eq!(
            DatabaseBackend::Sqlite.render_pagination(None, 5),
            " LIMIT -1 OFFSET 5"
        );
        assert_eq!(
            DatabaseBackend::Postgres.render_pagination(None, 5),
            " OFFSET 5"
        );
        assert_eq!(
            DatabaseBackend::Mssql.render_pagination(None, 5),
            " OFFSET 5 ROWS"
        );
        assert_eq!(
            DatabaseBackend::Sqlite.render_pagination(Some(2), 5),
            " LIMIT 2 OFFSET 5"
        );
        assert_eq!(DatabaseBackend::Sqlite.render_pagination(None, 0), "");
    }

    /// Drive a scan over in-memory rows the way repository reads do.
    fn scan(
        visible: &[bool],
        skip: i64,
        take: Option<i64>,
        budget: Option<i64>,
    ) -> crate::Result<(Vec<usize>, i64, usize)> {
        scan_with_overflow(visible, skip, take, budget, None)
    }

    fn scan_with_overflow(
        visible: &[bool],
        skip: i64,
        take: Option<i64>,
        budget: Option<i64>,
        overflow: Option<i64>,
    ) -> crate::Result<(Vec<usize>, i64, usize)> {
        let mut scan = VisibleRowScan::new(skip, take, budget).with_overflow_after_skip(overflow);
        let mut kept = Vec::new();
        let mut reads = 0;
        while let Some(batch) = scan.next_batch()? {
            reads += 1;
            let start = usize::try_from(batch.offset).unwrap();
            let end = (start + usize::try_from(batch.fetch).unwrap()).min(visible.len());
            let rows = (start.min(end)..end).collect::<Vec<_>>();
            let fetched = rows.len();
            let mut examined = 0;
            for row in rows.into_iter().take(batch.examine) {
                if !scan.wants_more() {
                    break;
                }
                examined += 1;
                scan.count_candidate(true)?;
                if scan.record(visible[row]) {
                    kept.push(row);
                }
            }
            scan.finish_batch(batch, fetched, examined);
        }
        Ok((kept, scan.position(), reads))
    }

    #[test]
    fn an_unlimited_read_keeps_rows_after_the_skip_in_a_short_batch() {
        // hidden, hidden, hidden, visible, visible: batches of 1, 2 and 4.
        let rows = [false, false, false, true, true];
        let (kept, position, _) = scan(&rows, 1, None, None).unwrap();
        assert_eq!(kept, vec![4]);
        assert_eq!(position, 5);
    }

    #[test]
    fn one_budget_covers_an_unlimited_read() {
        let rows = [true, false, false, true, false, false, true];
        // Every row fits: all visible rows after the skip.
        assert_eq!(scan(&rows, 1, None, Some(7)).unwrap().0, vec![3, 6]);
        // More rows than the budget remain: refused, not truncated.
        assert!(scan(&rows, 1, None, Some(6)).is_err());
        // A zero budget looks ahead once, then refuses.
        assert!(scan(&rows, 0, None, Some(0)).is_err());
        assert!(scan(&[], 0, None, Some(0)).unwrap().0.is_empty());
        // The fail-closed maximum counts rows after the skip before row
        // policy, and whichever bound is reached first refuses.
        assert_eq!(
            scan_with_overflow(&rows, 1, None, Some(7), Some(6))
                .unwrap()
                .0,
            vec![3, 6]
        );
        assert!(scan_with_overflow(&rows, 1, None, Some(7), Some(5)).is_err());
        assert!(scan_with_overflow(&rows, 1, None, None, Some(5)).is_err());
    }

    #[test]
    fn an_empty_page_reads_nothing() {
        let (kept, _, reads) = scan(&[false, true, true], 5, Some(0), Some(0)).unwrap();
        assert!(kept.is_empty());
        assert_eq!(reads, 0);
    }

    #[test]
    fn a_zero_budget_refuses_only_when_rows_exist() {
        let (kept, _, reads) = scan(&[], 0, Some(3), Some(0)).unwrap();
        assert!(kept.is_empty());
        assert_eq!(reads, 1);
        assert!(scan(&[true], 0, Some(3), Some(0)).is_err());
    }

    #[test]
    fn the_budget_bounds_candidate_rows_and_looks_ahead_once() {
        let rows = [true, false, false, true, false, false, true];
        // Two visible rows need four candidates.
        assert_eq!(scan(&rows, 0, Some(2), Some(4)).unwrap().0, vec![0, 3]);
        assert!(scan(&rows, 0, Some(2), Some(3)).is_err());
        // A budget that covers every row ends with a short look-ahead.
        assert_eq!(scan(&rows, 0, Some(9), Some(7)).unwrap().0, vec![0, 3, 6]);
        assert!(scan(&rows, 0, Some(9), Some(6)).is_err());
    }
}

mod keyset_null_handling {
    use super::super::{
        KeysetDirection, KeysetNulls, KeysetOrderColumn, render_keyset_after, render_keyset_before,
    };
    use crate::graphql::orm::dialect::DatabaseBackend;
    use crate::graphql::pagination::KeysetValue;

    /// A column without the `NOT NULL` marker renders exactly as before it existed.
    #[test]
    fn unmarked_columns_keep_explicit_null_handling() {
        let columns = [KeysetOrderColumn::desc("a"), KeysetOrderColumn::asc("b")];
        assert_eq!(
            columns.map(KeysetOrderColumn::order_sql),
            [
                "CASE WHEN a IS NULL THEN 1 ELSE 0 END ASC, a DESC",
                "CASE WHEN b IS NULL THEN 1 ELSE 0 END ASC, b ASC",
            ]
        );
        assert_eq!(
            columns[0].nulls_first().order_sql(),
            "CASE WHEN a IS NULL THEN 0 ELSE 1 END ASC, a DESC"
        );
        let cursor = [KeysetValue::Int(1), KeysetValue::Int(2)];
        assert_eq!(
            render_keyset_after(DatabaseBackend::Postgres, &columns, &cursor, 1)
                .unwrap()
                .0,
            "(((a IS NULL OR a < $1)) OR (a = $2 AND (b IS NULL OR b > $3)))"
        );
        assert_eq!(
            render_keyset_before(DatabaseBackend::Postgres, &columns, &cursor, 1)
                .unwrap()
                .0,
            "(((a IS NOT NULL AND a > $1)) OR (a = $2 AND (b IS NOT NULL AND b < $3)))"
        );
    }

    /// The order drops the null rank of the same columns whose comparisons drop
    /// theirs. A later marked column keeps a check for a drifted `NULL` where the
    /// rendered direction sorts it last, and the marker changes neither the binds
    /// nor the reversal.
    #[test]
    fn marked_columns_render_only_the_column() {
        let columns = [
            KeysetOrderColumn::asc("a").nulls_first(),
            KeysetOrderColumn::desc("b").not_null(),
            KeysetOrderColumn::asc("c").nulls_first().not_null(),
        ];
        assert_eq!(
            columns.map(KeysetOrderColumn::order_sql),
            [
                "CASE WHEN a IS NULL THEN 0 ELSE 1 END ASC, a ASC",
                "b DESC",
                "c ASC",
            ]
        );
        assert_eq!(columns[1].reversed().order_sql(), "b ASC");
        assert_eq!(
            (columns[2].reversed().direction, columns[2].reversed().nulls),
            (KeysetDirection::Desc, KeysetNulls::Last)
        );
        let unmarked = [
            KeysetOrderColumn::asc("a").nulls_first(),
            KeysetOrderColumn::desc("b"),
            KeysetOrderColumn::asc("c").nulls_first(),
        ];
        let cursor = [KeysetValue::Null, KeysetValue::Int(2), KeysetValue::Int(3)];
        let (after, binds) =
            render_keyset_after(DatabaseBackend::Postgres, &columns, &cursor, 4).unwrap();
        assert_eq!(
            after,
            "((a IS NOT NULL) OR (a IS NULL AND b < $4) \
             OR (a IS NULL AND b = $5 AND (c IS NULL OR c > $6)))"
        );
        assert_eq!(
            binds,
            render_keyset_after(DatabaseBackend::Postgres, &unmarked, &cursor, 4)
                .unwrap()
                .1
        );
        assert_eq!(
            render_keyset_before(DatabaseBackend::Postgres, &columns, &cursor, 4)
                .unwrap()
                .0,
            "((1 = 0) OR (a IS NULL AND (b IS NULL OR b > $4)) OR (a IS NULL AND b = $5 AND c < $6))"
        );
    }

    /// A marked first column gets an inclusive bound of its own. Only SQL Server
    /// names `NULL` in it: the other backends would stop seeking.
    #[test]
    fn a_marked_first_column_is_bounded_on_its_own() {
        let columns = [
            KeysetOrderColumn::desc("a").not_null(),
            KeysetOrderColumn::asc("b").not_null(),
        ];
        let cursor = [KeysetValue::Int(1), KeysetValue::Int(2)];
        let after = |backend| render_keyset_after(backend, &columns, &cursor, 3).unwrap();
        let before = |backend| render_keyset_before(backend, &columns, &cursor, 3).unwrap();
        assert_eq!(
            [
                after(DatabaseBackend::Postgres).0,
                before(DatabaseBackend::Postgres).0,
                after(DatabaseBackend::Sqlite).0,
                before(DatabaseBackend::Sqlite).0,
                after(DatabaseBackend::Mssql).0,
                before(DatabaseBackend::Mssql).0,
            ],
            [
                "(a <= $3 AND ((a < $4) OR (a = $5 AND (b IS NULL OR b > $6))))",
                "(a >= $3 AND ((a > $4) OR (a = $5 AND b < $6)))",
                "(a <= ? AND ((a < ?) OR (a = ? AND b > ?)))",
                "(a >= ? AND ((a > ?) OR (a = ? AND (b IS NULL OR b < ?))))",
                "((a IS NULL OR a <= @P3) AND (((a IS NULL OR a < @P4)) OR (a = @P5 AND b > @P6)))",
                "(a >= @P3 AND ((a > @P4) OR (a = @P5 AND (b IS NULL OR b < @P6))))",
            ]
        );
        assert_eq!(
            after(DatabaseBackend::Sqlite).1,
            [1, 1, 1, 2].map(crate::graphql::orm::SqlValue::Int)
        );
        // One strict comparison is that bound already, and a nullable first
        // column gets none: no index supplies its order.
        let single = [KeysetOrderColumn::desc("a").not_null()];
        assert_eq!(
            render_keyset_after(DatabaseBackend::Postgres, &single, &cursor[..1], 1)
                .unwrap()
                .0,
            "((a < $1))"
        );
        let nullable = [KeysetOrderColumn::desc("a"), columns[1]];
        assert_eq!(
            render_keyset_before(DatabaseBackend::Postgres, &nullable, &cursor, 1)
                .unwrap()
                .0,
            "(((a IS NOT NULL AND a > $1)) OR (a = $2 AND b < $3))"
        );
    }
}
