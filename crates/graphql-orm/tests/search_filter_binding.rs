//! Generated root search filters over physical names shared by the native
//! search join, and query and search ordering over escaped primary keys.
//! SQL Server uses the same filters and ordering with fallback ranking.
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "mssql"),
    all(feature = "postgres", feature = "mssql"),
)))]

#[cfg(feature = "mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;
#[path = "search_filter_binding/search_relation_primary_keys.rs"]
mod search_relation_primary_keys;

use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
// The native helper normally uses the alias `s`.
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(table = "s", auth = "none", default_sort = "s.__gom_search_pk DESC")
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "s",
        auth = "none",
        default_sort = r#"__gom_search_pk DESC, "a"",""category" DESC"#
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        table = "s",
        auth = "none",
        schema_policy = "external_writable",
        default_sort = "__gom_search_pk DESC, [a]],[category] DESC"
    )
)]
#[cfg_attr(
    not(feature = "mssql"),
    graphql_orm(search(index = true, fallback = "disabled"))
)]
struct SearchFilterRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[cfg_attr(feature = "postgres", graphql_orm(db_column = r#""a"",""category""#))]
    #[cfg_attr(feature = "mssql", graphql_orm(db_column = "[a]],[category]"))]
    #[sortable]
    id: i64,
    #[graphql_orm(db_column = "__gom_search_pk")]
    #[filterable(type = "int64")]
    category: i64,
    #[graphql_orm(db_column = "__gom_search_score")]
    #[filterable(type = "int64")]
    priority: i64,
    #[graphql_orm(searchable(weight = "A"))]
    #[filterable(type = "string")]
    title: String,
}

#[cfg(not(feature = "mssql"))]
schema_roots! { query_custom_ops: [], entities: [SearchFilterRecord] }
#[cfg(feature = "mssql")]
schema_roots! { backend: "mssql", schema_policy: "external_writable", query_custom_ops: [], entities: [SearchFilterRecord] }

#[test]
fn generated_search_sql_keeps_ordinary_filter_operators_and_binds() {
    let filter = SearchFilterRecordWhereInput {
        title: Some(StringFilter {
            eq: Some("ordinary".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let dialect = current_backend();
    let table = dialect.render_identifier_path(SearchFilterRecord::TABLE_NAME);
    let (clauses, values) = filter.to_sql_search_conditions(dialect, &table);
    let (expected_search, expected_non_search) = match dialect {
        DatabaseBackend::Sqlite => ("s.\"title\" = ?", "title = ?"),
        DatabaseBackend::Postgres => ("s.\"title\" = $1", "title = $1"),
        DatabaseBackend::Mssql => ("[s].[title] = @P1", "[title] = @P1"),
        DatabaseBackend::Mysql => unreachable!(),
    };
    let (non_search_clauses, non_search_values) = filter.to_sql_conditions();
    assert_eq!(clauses, [expected_search]);
    assert_eq!(non_search_clauses, [expected_non_search]);
    assert_eq!(values, non_search_values);
}

#[tokio::test]
async fn root_search_filters_bind_to_entity_columns() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "sqlite")]
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?;
    #[cfg(feature = "postgres")]
    let db = Database::new(owned_postgres::OwnedPostgres::pool("search-filter-binding", 1).await?);
    #[cfg(feature = "mssql")]
    let (db, mut owner) = {
        let owner = owned_mssql::OwnedSqlServer::start().await?;
        owned_mssql::execute_batch(
            &owner.connection_string,
            "CREATE TABLE s ([a]],[category] BIGINT PRIMARY KEY, __gom_search_pk BIGINT NOT NULL, \
             __gom_search_score BIGINT NOT NULL, title NVARCHAR(128) NOT NULL);",
        )
        .await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        (
            Database::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build()
                .with_authorized_scan_config(AuthorizedScanConfig::new([17; 32], 4, 20)),
            owner,
        )
    };

    #[cfg(not(feature = "mssql"))]
    {
        let plan = db
            .schema()
            .plan_migration_to_entities(
                "search-filter-init",
                "search filter binding test",
                &[SearchFilterRecord::metadata()],
            )
            .await?;
        db.schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await?;
    }
    // The matching category is different from the document's key (id) and
    // the entity's priority is different from the document's ranking score.
    for (id, category, priority) in [(11, 7, 13), (7, 9, 13), (12, 7, 42)] {
        SearchFilterRecord::insert(
            &db,
            CreateSearchFilterRecordInput {
                id,
                category,
                priority,
                title: "identical search text".into(),
            },
        )
        .await?;
    }

    let listed = EntityQuery::<SearchFilterRecord>::new()
        .default_order()
        .fetch_all(&db)
        .await?;
    #[cfg(feature = "sqlite")]
    let expected = [7, 11, 12];
    #[cfg(not(feature = "sqlite"))]
    let expected = [7, 12, 11];
    assert_eq!(
        listed.iter().map(|row| row.id).collect::<Vec<_>>(),
        expected
    );

    let schema = schema_builder(db.clone()).finish();
    // Equal scores leave the default order to break ties, including the
    // escaped primary key. SQL Server exercises the fallback search.
    let response = schema
        .execute(
            r#"{ searchFilterRecordsSearch(search: {query: "identical"}, page: {limit: 3}) {
                edges { node { id } }
                pageInfo { totalCount }
            } }"#,
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json = response.data.into_json()?;
    let result = &json["searchFilterRecordsSearch"];
    assert_eq!(result["pageInfo"]["totalCount"], 3);
    let ids = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, expected);

    // PostgreSQL accepts a repeated sort column. Inspect the prepared SQL on
    // the fixture's single connection to verify both reads omit the tie-break.
    #[cfg(feature = "postgres")]
    {
        let order = SearchFilterRecord::DEFAULT_SORT;
        let statements: Vec<String> = sqlx::query_scalar(
            "SELECT statement FROM pg_prepared_statements WHERE strpos(statement, $1) > 0",
        )
        .bind(order)
        .fetch_all(db.pool())
        .await?;
        assert!(statements.iter().any(|sql| sql.contains("ts_rank_cd")));
        assert!(statements.iter().any(|sql| !sql.contains("ts_rank_cd")));
        for statement in statements {
            let (_, after_order) = statement.split_once(order).unwrap();
            assert!(
                !after_order.contains(SearchFilterRecord::PRIMARY_KEY),
                "{statement}"
            );
        }
    }

    let response = schema
        .execute(
            r#"{
                searchFilterRecordsSearch(
                    search: {query: "identical"}
                    where: {and: [{or: [{category: {eq: 7}}, {category: {eq: 99}}]},
                                  {not: {priority: {eq: 42}}}]}
                ) {
                    edges { score node { id category priority } }
                    pageInfo { totalCount }
                }
            }"#,
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json = response.data.into_json()?;
    let result = &json["searchFilterRecordsSearch"];
    assert_eq!(result["pageInfo"]["totalCount"], 1);
    let edges = result["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0]["node"],
        graphql_orm::serde_json::json!({"id": 11, "category": 7, "priority": 13})
    );
    let score = edges[0]["score"].as_f64().unwrap();
    assert!(score > 0.0 && score != 13.0, "{score}");
    drop(schema);
    #[cfg(not(feature = "mssql"))]
    db.pool().close().await;
    #[cfg(feature = "mssql")]
    {
        drop(db);
        owner.cleanup()?;
    }
    Ok(())
}

#[cfg(feature = "mssql")]
mod mssql_collation_search {
    use super::owned_mssql;
    use graphql_orm::futures::future::BoxFuture;
    use graphql_orm::prelude::*;
    use std::any::Any;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        graphql_orm::async_graphql::SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        backend = "mssql",
        table = "mssql_collation_catalogs",
        plural = "MssqlCollationCatalogs",
        auth = "none",
        schema_policy = "external_writable"
    )]
    pub struct MssqlCollationCatalog {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: i64,
        pub lookup_key: String,
        #[graphql_orm(searchable(weight = "A"))]
        pub title: String,
        #[graphql_orm(search_relation(fields = ["label"], weight = "B"))]
        #[relation(
            target = "MssqlCollationLabel",
            from = "lookup_key",
            to = "lookup_key",
            multiple,
            emit_fk = false
        )]
        pub labels: Vec<MssqlCollationLabel>,
    }

    #[graphql_orm::async_graphql::ComplexObject]
    impl MssqlCollationCatalog {}

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "mssql_collation_labels",
        plural = "MssqlCollationLabels",
        auth = "none",
        schema_policy = "external_writable"
    )]
    pub struct MssqlCollationLabel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: i64,
        pub lookup_key: String,
        #[graphql_orm(read_policy = "label.read")]
        pub label: String,
    }

    schema_roots! {
        backend: "mssql",
        schema_policy: "external_writable",
        query_custom_ops: [],
        entities: [MssqlCollationCatalog, MssqlCollationLabel],
    }

    struct DenyLabelId(i64);

    impl FieldPolicy<MssqlBackend> for DenyLabelId {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database<MssqlBackend>,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "MssqlCollationLabel"
                    && field == "label"
                    && let Some(label) =
                        record.and_then(|r| r.downcast_ref::<MssqlCollationLabel>())
                {
                    return Ok(label.id != self.0);
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database<MssqlBackend>,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    #[tokio::test]
    async fn mssql_default_collation_search_relation_batch_denies_case_and_trailing_space_variants()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owned_mssql::OwnedSqlServer::start().await?;
        owned_mssql::execute_batch(
            &owner.connection_string,
            "CREATE TABLE mssql_collation_catalogs (\
                id BIGINT PRIMARY KEY, \
                lookup_key NVARCHAR(64) NOT NULL, \
                title NVARCHAR(128) NOT NULL\
             );\
             CREATE TABLE mssql_collation_labels (\
                id BIGINT PRIMARY KEY, \
                lookup_key NVARCHAR(64) NOT NULL, \
                label NVARCHAR(128) NOT NULL\
             );\
             INSERT INTO mssql_collation_catalogs (id, lookup_key, title) VALUES \
                (1, N'abc', N'collationbatch exact'), \
                (2, N'ABC', N'collationbatch upper'), \
                (3, N'abc   ', N'collationbatch padded'), \
                (4, N'other', N'collationbatch allowed'), \
                (5, N'ａｂｃ', N'collationbatch fullwidth'), \
                (6, N'abc' + NCHAR(0), N'collationbatch nul');\
             INSERT INTO mssql_collation_labels (id, lookup_key, label) VALUES \
                (10, N'abc', N'restricted'), \
                (20, N'other', N'public');",
        )
        .await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        let mut db = Database::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build()
            .with_authorized_scan_config(AuthorizedScanConfig::new([17; 32], 10, 50));
        db.set_field_policy(DenyLabelId(10));

        let schema = schema_builder(db.clone()).finish();
        let response = schema
            .execute(
                r#"{
                    mssqlCollationCatalogsSearch(search: {query: "collationbatch"}) {
                        edges { node { id lookupKey } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let json = response.data.into_json()?;
        let result = &json["mssqlCollationCatalogsSearch"];
        assert_eq!(
            result["edges"],
            graphql_orm::serde_json::json!([{"node": {"id": 4, "lookupKey": "other"}}]),
            "default SQL Server collation must deny case, trailing-space, full-width, and NUL-variant hits"
        );
        assert_eq!(result["pageInfo"]["totalCount"], 1);

        drop(schema);
        drop(db);
        owner.cleanup()?;
        Ok(())
    }

    #[tokio::test]
    async fn mssql_hungarian_collation_search_relation_batch_denies_digraph_expansion_variant()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owned_mssql::OwnedSqlServer::start().await?;
        owned_mssql::execute_batch(
            &owner.connection_string,
            "CREATE TABLE mssql_collation_catalogs (\
                id BIGINT PRIMARY KEY, \
                lookup_key NVARCHAR(64) COLLATE Hungarian_CI_AS NOT NULL, \
                title NVARCHAR(128) NOT NULL\
             );\
             CREATE TABLE mssql_collation_labels (\
                id BIGINT PRIMARY KEY, \
                lookup_key NVARCHAR(64) COLLATE Hungarian_CI_AS NOT NULL, \
                label NVARCHAR(128) NOT NULL\
             );\
             INSERT INTO mssql_collation_catalogs (id, lookup_key, title) VALUES \
                (1, N'accsa', N'hungarianbatch exact'), \
                (2, N'acscsa', N'hungarianbatch onlyvariant digraph'), \
                (4, N'other', N'hungarianbatch onlyvariant allowed');\
             INSERT INTO mssql_collation_labels (id, lookup_key, label) VALUES \
                (10, N'accsa', N'restricted'), \
                (20, N'other', N'public');",
        )
        .await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        let mut db = Database::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build()
            .with_authorized_scan_config(AuthorizedScanConfig::new([17; 32], 10, 50));
        db.set_field_policy(DenyLabelId(10));

        let schema = schema_builder(db.clone()).finish();

        // Both exact key (`accsa`) and Hungarian digraph-equivalent key (`acscsa`)
        // in the same chunk must be denied while unrelated `other` stays visible.
        let response = schema
            .execute(
                r#"{
                    mssqlCollationCatalogsSearch(search: {query: "hungarianbatch"}) {
                        edges { node { id lookupKey } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let json = response.data.into_json()?;
        let result = &json["mssqlCollationCatalogsSearch"];
        assert_eq!(
            result["edges"],
            graphql_orm::serde_json::json!([{"node": {"id": 4, "lookupKey": "other"}}]),
            "Hungarian_CI_AS must deny digraph-equivalent hit `acscsa` while keeping `other` visible"
        );
        assert_eq!(result["pageInfo"]["totalCount"], 1);

        // Even when only the unmatched variant (`acscsa`) and `other` appear in the
        // chunk, the database-decided recheck must deny `acscsa` and keep `other`.
        let variant_only = schema
            .execute(
                r#"{
                    mssqlCollationCatalogsSearch(search: {query: "onlyvariant"}) {
                        edges { node { id lookupKey } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .await;
        assert!(variant_only.errors.is_empty(), "{:?}", variant_only.errors);
        let variant_json = variant_only.data.into_json()?;
        let variant_result = &variant_json["mssqlCollationCatalogsSearch"];
        assert_eq!(
            variant_result["edges"],
            graphql_orm::serde_json::json!([{"node": {"id": 4, "lookupKey": "other"}}]),
            "Hungarian_CI_AS unmatched denied target row must deny `acscsa` without hiding `other`"
        );
        assert_eq!(variant_result["pageInfo"]["totalCount"], 1);

        drop(schema);
        drop(db);
        owner.cleanup()?;
        Ok(())
    }

    #[tokio::test]
    async fn mssql_nchar_padded_key_search_relation_batch_avoids_redundant_rechecks_and_caches_policy_by_pk()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        struct CaptureSql(Arc<Mutex<Vec<String>>>);
        impl ReadQueryObserver for CaptureSql {
            fn on_read(&self, sql: &str, _: usize) {
                self.0.lock().unwrap().push(sql.to_owned());
            }
        }

        #[derive(Clone, Copy)]
        struct DeniedLabel(Option<i64>);

        struct CountingLabelPolicy {
            label_checks: Arc<AtomicUsize>,
        }

        impl FieldPolicy<MssqlBackend> for CountingLabelPolicy {
            fn can_read_field<'a>(
                &'a self,
                ctx: &'a async_graphql::Context<'_>,
                _: &'a Database<MssqlBackend>,
                entity: &'static str,
                field: &'static str,
                _: Option<&'static str>,
                record: Option<&'a (dyn Any + Send + Sync)>,
            ) -> BoxFuture<'a, async_graphql::Result<bool>> {
                Box::pin(async move {
                    if entity == "MssqlCollationLabel"
                        && field == "label"
                        && let Some(label) =
                            record.and_then(|r| r.downcast_ref::<MssqlCollationLabel>())
                    {
                        self.label_checks.fetch_add(1, Ordering::SeqCst);
                        let denied = ctx.data_opt::<DeniedLabel>().and_then(|d| d.0);
                        return Ok(denied != Some(label.id));
                    }
                    Ok(true)
                })
            }

            fn can_write_field<'a>(
                &'a self,
                _: &'a async_graphql::Context<'_>,
                _: &'a Database<MssqlBackend>,
                _: &'static str,
                _: &'static str,
                _: Option<&'static str>,
                _: Option<&'a (dyn Any + Send + Sync)>,
                _: Option<&'a (dyn Any + Send + Sync)>,
            ) -> BoxFuture<'a, async_graphql::Result<bool>> {
                Box::pin(async { Ok(true) })
            }
        }

        let mut owner = owned_mssql::OwnedSqlServer::start().await?;
        owned_mssql::execute_batch(
            &owner.connection_string,
            "CREATE TABLE mssql_collation_catalogs (\
                id BIGINT PRIMARY KEY, \
                lookup_key NVARCHAR(64) NOT NULL, \
                title NVARCHAR(128) NOT NULL\
             );\
             CREATE TABLE mssql_collation_labels (\
                id BIGINT PRIMARY KEY, \
                lookup_key NCHAR(16) NOT NULL, \
                label NVARCHAR(128) NOT NULL\
             );\
             INSERT INTO mssql_collation_catalogs (id, lookup_key, title) VALUES \
                (1, N'alpha', N'ncharbatch one'), \
                (2, N'beta', N'ncharbatch two'), \
                (3, N'gamma', N'ncharbatch three'), \
                (4, N'delta', N'ncharbatch four');\
             INSERT INTO mssql_collation_labels (id, lookup_key, label) VALUES \
                (10, N'alpha', N'public one'), \
                (20, N'beta', N'restricted two'), \
                (30, N'gamma', N'public three'), \
                (40, N'delta', N'public four');",
        )
        .await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        let label_checks = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let mut db = Database::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build()
            .with_authorized_scan_config(AuthorizedScanConfig::new([17; 32], 10, 50))
            .with_read_query_observer(CaptureSql(observed.clone()));
        db.set_field_policy(CountingLabelPolicy {
            label_checks: label_checks.clone(),
        });

        let schema = schema_builder(db.clone()).finish();
        let query = r#"{
            mssqlCollationCatalogsSearch(search: {query: "ncharbatch"}) {
                edges { node { id lookupKey } }
                pageInfo { totalCount }
            }
        }"#;

        // All-allowed NCHAR(16) padded keys keep trailing spaces under
        // CAST(lookup_key AS NVARCHAR(MAX)), so none byte-matches the trimmed
        // bind, yet all returned rows are allowed and must stay on one IN query.
        let allowed = schema
            .execute(async_graphql::Request::new(query).data(DeniedLabel(None)))
            .await;
        assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
        let allowed_json = allowed.data.into_json()?;
        assert_eq!(
            allowed_json["mssqlCollationCatalogsSearch"]["pageInfo"]["totalCount"],
            4
        );
        let allowed_queries = observed
            .lock()
            .unwrap()
            .iter()
            .filter(|sql| sql.contains("mssql_collation_labels"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            allowed_queries.len(),
            1,
            "all-allowed NCHAR(16) padded batch must issue a single IN (...) query without per-key rechecks: {allowed_queries:?}"
        );
        assert!(
            allowed_queries[0].contains(" IN ("),
            "batched lookup must use IN (...): {}",
            allowed_queries[0]
        );
        assert_eq!(
            label_checks.load(Ordering::SeqCst),
            4,
            "all-allowed NCHAR(16) batch must evaluate each target row once"
        );

        // When one padded target row (`id = 20`) is denied, per-key rechecks
        // attribute the denial to `beta` (id 2), keep the other 3 visible,
        // keep query count <= N + 1 (1 + 4 = 5), and reuse the batch's cached
        // policy decisions by target PK.
        observed.lock().unwrap().clear();
        label_checks.store(0, Ordering::SeqCst);
        let denied = schema
            .execute(async_graphql::Request::new(query).data(DeniedLabel(Some(20))))
            .await;
        assert!(denied.errors.is_empty(), "{:?}", denied.errors);
        let denied_json = denied.data.into_json()?;
        let denied_result = &denied_json["mssqlCollationCatalogsSearch"];
        assert_eq!(denied_result["pageInfo"]["totalCount"], 3);
        let mut visible_ids = denied_result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|edge| edge["node"]["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        visible_ids.sort();
        assert_eq!(visible_ids, vec![1, 3, 4]);
        let denied_queries = observed
            .lock()
            .unwrap()
            .iter()
            .filter(|sql| sql.contains("mssql_collation_labels"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            denied_queries.len(),
            5,
            "denied NCHAR(16) chunk must issue 1 batch IN (...) plus 4 per-key rechecks (<= N + 1): {denied_queries:?}"
        );
        assert_eq!(
            label_checks.load(Ordering::SeqCst),
            4,
            "per-key rechecks on NCHAR(16) chunk must reuse cached batch policy results by target primary key"
        );

        drop(schema);
        drop(db);
        owner.cleanup()?;
        Ok(())
    }
}
