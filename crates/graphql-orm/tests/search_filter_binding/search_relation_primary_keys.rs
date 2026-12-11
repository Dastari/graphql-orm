//! Batched `search_relation` field-policy checks over targets keyed by a Uuid,
//! Bool, Bytes or composite primary key.
//!
//! Each fixture puts allowed and denied target rows in one chunk. The label
//! join column compares case-insensitively and some stored join keys differ in
//! case from the catalog keys, so the per-key rechecks have to take both allow
//! and deny decisions from the chunk's primary-key policy cache. One evaluation
//! per target row shows that every recheck found its row's cached decision, and
//! the visible hits show that no two primary keys shared one.
//!
//! All four key shapes are supported as `search_relation` targets on SQLite,
//! PostgreSQL and SQL Server. A Bool key limits its target table to two rows.
//! SQL Server cannot key a `VARBINARY(MAX)` column, so its Bytes fixture uses
//! an externally owned `VARBINARY(16)` key.

#[cfg(feature = "_mssql")]
use super::owned_mssql;
#[cfg(feature = "postgres")]
use super::owned_postgres;

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use std::any::Any;
use std::marker::PhantomData;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

trait LabelRecord {
    fn label(&self) -> &str;
}

/// Denies `label` on target rows whose label starts with `restricted`, and
/// counts every target row evaluation.
struct DenyRestrictedLabels<T> {
    entity: &'static str,
    checks: Arc<AtomicUsize>,
    target: PhantomData<fn() -> T>,
}

impl<T: LabelRecord + Send + Sync + 'static> FieldPolicy for DenyRestrictedLabels<T> {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if entity == self.entity
                && field == "label"
                && let Some(target) = record.and_then(|record| record.downcast_ref::<T>())
            {
                self.checks.fetch_add(1, Ordering::SeqCst);
                return Ok(!target.label().starts_with("restricted"));
            }
            Ok(true)
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Clone, Default)]
struct CaptureSql(Arc<Mutex<Vec<(String, usize)>>>);

impl ReadQueryObserver for CaptureSql {
    fn on_read(&self, sql: &str, rows: usize) {
        self.0.lock().unwrap().push((sql.to_owned(), rows));
    }
}

/// One owned, empty database with a catalog table and a label target table.
struct Fixture {
    db: Database,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Fixture {
    /// `mssql_label_columns` declares the externally owned SQL Server label
    /// table apart from its `catalog_id` and `label` columns.
    async fn open(
        entities: &[&'static graphql_orm::graphql::orm::EntityMetadata],
        catalog_table: &str,
        label_table: &str,
        mssql_label_columns: &str,
    ) -> TestResult<Self> {
        #[cfg(feature = "sqlite")]
        {
            let _ = (catalog_table, mssql_label_columns);
            let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?;
            let plan = build_migration_plan(
                DatabaseBackend::Sqlite,
                &SchemaModel {
                    extensions: Vec::new(),
                    tables: Vec::new(),
                },
                &SchemaModel::from_entities(entities),
            );
            let mut collated = false;
            for statement in &plan.statements {
                let statement =
                    if statement.contains("CREATE TABLE") && statement.contains(label_table) {
                        assert!(
                            statement.contains("catalog_id TEXT NOT NULL"),
                            "unexpected {label_table} DDL: {statement}"
                        );
                        collated = true;
                        statement.replace(
                            "catalog_id TEXT NOT NULL",
                            "catalog_id TEXT NOT NULL COLLATE NOCASE",
                        )
                    } else {
                        statement.clone()
                    };
                graphql_orm::sqlx::query(&statement)
                    .execute(db.pool())
                    .await?;
            }
            assert!(collated, "no {label_table} table was planned");
            Ok(Self { db })
        }
        #[cfg(feature = "postgres")]
        {
            let _ = (catalog_table, mssql_label_columns);
            let db = Database::new(
                owned_postgres::OwnedPostgres::pool("search-relation-keys", 2).await?,
            );
            let plan = db
                .schema()
                .plan_migration_to_entities(
                    "search-relation-keys",
                    "search relation primary key shapes",
                    entities,
                )
                .await?;
            db.schema()
                .apply_migration(&plan, ApplyOptions::default())
                .await?;
            graphql_orm::sqlx::query(
                "CREATE COLLATION fixture_case_insensitive \
                 (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
            )
            .execute(db.pool())
            .await?;
            graphql_orm::sqlx::query(&format!(
                "ALTER TABLE {label_table} \
                 ALTER COLUMN catalog_id TYPE TEXT COLLATE fixture_case_insensitive"
            ))
            .execute(db.pool())
            .await?;
            Ok(Self { db })
        }
        #[cfg(feature = "_mssql")]
        {
            let _ = entities;
            let owner = owned_mssql::OwnedSqlServer::start().await?;
            owned_mssql::execute_batch(
                &owner.connection_string,
                &format!(
                    "CREATE TABLE {catalog_table} (\
                        id NVARCHAR(64) PRIMARY KEY, \
                        title NVARCHAR(128) NOT NULL\
                     );\
                     CREATE TABLE {label_table} (\
                        {mssql_label_columns}, \
                        catalog_id NVARCHAR(64) COLLATE Latin1_General_100_CI_AS NOT NULL, \
                        label NVARCHAR(128) NOT NULL\
                     );"
                ),
            )
            .await?;
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &owner.connection_string,
            )
            .await?;
            let db = Database::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build()
                .with_authorized_scan_config(AuthorizedScanConfig::new([17; 32], 10, 50));
            Ok(Self { db, owner })
        }
    }

    /// Run fixture SQL that is portable across the three backends.
    async fn execute(&self, sql: &str) -> TestResult {
        #[cfg(not(feature = "_mssql"))]
        graphql_orm::sqlx::query(sql)
            .execute(self.db.pool())
            .await?;
        #[cfg(feature = "_mssql")]
        owned_mssql::execute_batch(&self.owner.connection_string, sql).await?;
        Ok(())
    }

    /// Install the label policy and a read observer on the seeded database.
    fn guarded<T: LabelRecord + Send + Sync + 'static>(
        &self,
        entity: &'static str,
    ) -> (Database, Arc<AtomicUsize>, CaptureSql) {
        let checks = Arc::new(AtomicUsize::new(0));
        let observed = CaptureSql::default();
        let mut db = self.db.clone();
        db.set_field_policy(DenyRestrictedLabels::<T> {
            entity,
            checks: checks.clone(),
            target: PhantomData,
        });
        (
            db.with_read_query_observer(observed.clone()),
            checks,
            observed,
        )
    }

    fn close(self) -> TestResult {
        #[cfg(feature = "_mssql")]
        {
            let Self { db, mut owner } = self;
            drop(db);
            owner.cleanup()?;
        }
        Ok(())
    }
}

struct Expected {
    root: &'static str,
    label_table: &'static str,
    visible: &'static [&'static str],
    /// Target primary-key columns, each projected by every target read.
    key_columns: usize,
    /// Catalog keys, all carried by the one batched `IN (...)` read.
    batch_keys: usize,
    /// Sorted row counts of the per-key rechecks: one recheck for every key
    /// not already denied by an exact match in the batched read.
    recheck_rows: &'static [usize],
    /// One evaluation per target row, all of them returned by the batched read.
    label_checks: usize,
}

async fn assert_search<Q, M, S>(
    schema: async_graphql::Schema<Q, M, S>,
    checks: &AtomicUsize,
    observed: &CaptureSql,
    expected: Expected,
) -> TestResult
where
    Q: async_graphql::ObjectType + 'static,
    M: async_graphql::ObjectType + 'static,
    S: async_graphql::SubscriptionType + 'static,
{
    let root = expected.root;
    let response = schema
        .execute(format!(
            "{{ {root}(search: {{query: \"keyshape\"}}) {{ \
               edges {{ node {{ id }} }} pageInfo {{ totalCount }} }} }}"
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json = response.data.into_json()?;
    let mut visible = json[root]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    visible.sort();
    assert_eq!(
        visible, expected.visible,
        "hits backed by a denied target row must be withheld and the rest returned"
    );
    assert_eq!(json[root]["pageInfo"]["totalCount"], expected.visible.len());
    let reads = observed
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(sql, _)| sql.contains(expected.label_table))
        .cloned()
        .collect::<Vec<_>>();
    for (sql, _) in &reads {
        for column in 0..expected.key_columns {
            assert!(
                sql.contains(&format!(" AS __gom_search_rel_pk_{column}")),
                "every target read must project the whole primary key: {sql}"
            );
        }
        assert!(
            !sql.contains(&format!("__gom_search_rel_pk_{}", expected.key_columns)),
            "unexpected primary-key projection: {sql}"
        );
    }
    let ((batch_sql, batch_rows), rechecks) = reads.split_first().expect("no target read");
    let dialect = current_backend();
    let placeholders = (1..=expected.batch_keys)
        .map(|index| dialect.placeholder(index))
        .collect::<Vec<_>>()
        .join(", ");
    assert!(
        batch_sql.ends_with(&format!(" IN ({placeholders})")),
        "the first target read must batch every key in one chunk: {batch_sql}"
    );
    assert_eq!(
        *batch_rows, expected.label_checks,
        "the batched read must return every target row"
    );
    let by_key = format!(" = {}", dialect.placeholder(1));
    assert!(
        rechecks
            .iter()
            .all(|(sql, _)| !sql.contains(" IN (") && sql.ends_with(&by_key)),
        "later target reads must be per-key rechecks: {rechecks:?}"
    );
    let mut recheck_rows = rechecks.iter().map(|(_, rows)| *rows).collect::<Vec<_>>();
    recheck_rows.sort_unstable();
    assert_eq!(
        recheck_rows, expected.recheck_rows,
        "one recheck must run for each key not denied by an exact match: {rechecks:?}"
    );
    assert_eq!(
        checks.load(Ordering::SeqCst),
        expected.label_checks,
        "per-key rechecks must take every decision from the primary-key cache"
    );
    Ok(())
}

/// The searched entity and schema roots, which differ between fixtures only in
/// names.
// rustfmt re-indents multi-line attributes here on every run.
#[rustfmt::skip]
macro_rules! searched_catalog {
    ($catalog:ident, $label:ident, $target:literal, $table:literal, $plural:literal, $create:ident) => {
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
        #[cfg_attr(
            not(feature = "_mssql"),
            graphql_entity(table = $table, plural = $plural, auth = "none"),
            graphql_orm(search(index = true))
        )]
        #[cfg_attr(
            feature = "_mssql",
            graphql_entity(
                table = $table,
                plural = $plural,
                auth = "none",
                schema_policy = "external_writable"
            )
        )]
        pub struct $catalog {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[sortable]
            pub id: String,
            #[graphql_orm(searchable(weight = "A"))]
            pub title: String,
            #[graphql_orm(search_relation(fields = ["label"], weight = "B"))]
            #[relation(
                target = $target,
                from = "id",
                to = "catalog_id",
                multiple,
                emit_fk = false
            )]
            pub labels: Vec<$label>,
        }

        #[graphql_orm::async_graphql::ComplexObject]
        impl $catalog {}

        impl LabelRecord for $label {
            fn label(&self) -> &str {
                &self.label
            }
        }

        // Only the searched entity needs roots; SQL Server generates no
        // mutation root for an externally owned composite-key target.
        #[cfg(not(feature = "_mssql"))]
        schema_roots! { query_custom_ops: [], entities: [$catalog] }
        #[cfg(feature = "_mssql")]
        schema_roots! {
            backend: "mssql",
            schema_policy: "external_writable",
            query_custom_ops: [],
            entities: [$catalog],
        }

        pub async fn seed_catalogs(db: &Database, ids: &[&str]) -> TestResult {
            for id in ids {
                $catalog::insert(
                    db,
                    $create {
                        id: (*id).to_owned(),
                        title: format!("keyshape {id}"),
                    },
                )
                .await?;
            }
            Ok(())
        }
    };
}

mod uuid_key {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        not(feature = "_mssql"),
        graphql_entity(table = "uuid_key_labels", plural = "UuidKeyLabels", auth = "none")
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            table = "uuid_key_labels",
            plural = "UuidKeyLabels",
            auth = "none",
            schema_policy = "external_writable"
        )
    )]
    pub struct UuidKeyLabel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: graphql_orm::uuid::Uuid,
        pub catalog_id: String,
        #[graphql_orm(read_policy = "label.read")]
        pub label: String,
    }

    searched_catalog!(
        UuidKeyCatalog,
        UuidKeyLabel,
        "UuidKeyLabel",
        "uuid_key_catalogs",
        "UuidKeyCatalogs",
        CreateUuidKeyCatalogInput
    );

    #[tokio::test]
    async fn search_relation_policy_cache_separates_uuid_target_keys() -> TestResult {
        let fixture = Fixture::open(
            &[UuidKeyCatalog::metadata(), UuidKeyLabel::metadata()],
            "uuid_key_catalogs",
            "uuid_key_labels",
            "id UNIQUEIDENTIFIER PRIMARY KEY",
        )
        .await?;
        seed_catalogs(&fixture.db, &["Alpha", "Beta", "Gamma", "Delta"]).await?;
        // The keys differ only in their last digit.
        for (id, catalog_id, label) in [
            (0x1_u128, "Alpha", "public alpha"),
            (0x2, "Beta", "restricted beta"),
            (0x3, "gamma", "restricted gamma"),
            (0x4, "delta", "public delta"),
        ] {
            UuidKeyLabel::insert(
                &fixture.db,
                CreateUuidKeyLabelInput {
                    id: graphql_orm::uuid::Uuid::from_u128(
                        0xabcdef12_3456_789a_bcde_012345678900 + id,
                    ),
                    catalog_id: catalog_id.to_owned(),
                    label: label.to_owned(),
                },
            )
            .await?;
        }
        #[cfg(not(feature = "_mssql"))]
        UuidKeyCatalog::rebuild_search_index(&fixture.db).await?;

        let (db, checks, observed) = fixture.guarded::<UuidKeyLabel>("UuidKeyLabel");
        assert_search(
            schema_builder(db).finish(),
            &checks,
            &observed,
            Expected {
                root: "uuidKeyCatalogsSearch",
                label_table: "uuid_key_labels",
                visible: &["Alpha", "Delta"],
                key_columns: 1,
                batch_keys: 4,
                recheck_rows: &[1, 1, 1],
                label_checks: 4,
            },
        )
        .await?;
        fixture.close()
    }
}

mod bool_key {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        not(feature = "_mssql"),
        graphql_entity(table = "bool_key_labels", plural = "BoolKeyLabels", auth = "none")
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            table = "bool_key_labels",
            plural = "BoolKeyLabels",
            auth = "none",
            schema_policy = "external_writable"
        )
    )]
    pub struct BoolKeyLabel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: bool,
        pub catalog_id: String,
        #[graphql_orm(read_policy = "label.read")]
        pub label: String,
    }

    searched_catalog!(
        BoolKeyCatalog,
        BoolKeyLabel,
        "BoolKeyLabel",
        "bool_key_catalogs",
        "BoolKeyCatalogs",
        CreateBoolKeyCatalogInput
    );

    #[tokio::test]
    async fn search_relation_policy_cache_separates_bool_target_keys() -> TestResult {
        // Run both assignments so each Bool value is once the denied row.
        for denied in [false, true] {
            let fixture = Fixture::open(
                &[BoolKeyCatalog::metadata(), BoolKeyLabel::metadata()],
                "bool_key_catalogs",
                "bool_key_labels",
                "id BIT PRIMARY KEY",
            )
            .await?;
            seed_catalogs(&fixture.db, &["Alpha", "Beta", "Gamma"]).await?;
            for (id, catalog_id, label) in [
                (!denied, "alpha", "public alpha"),
                (denied, "beta", "restricted beta"),
            ] {
                BoolKeyLabel::insert(
                    &fixture.db,
                    CreateBoolKeyLabelInput {
                        id,
                        catalog_id: catalog_id.to_owned(),
                        label: label.to_owned(),
                    },
                )
                .await?;
            }
            #[cfg(not(feature = "_mssql"))]
            BoolKeyCatalog::rebuild_search_index(&fixture.db).await?;

            let (db, checks, observed) = fixture.guarded::<BoolKeyLabel>("BoolKeyLabel");
            assert_search(
                schema_builder(db).finish(),
                &checks,
                &observed,
                Expected {
                    root: "boolKeyCatalogsSearch",
                    label_table: "bool_key_labels",
                    // `Gamma` has no target row.
                    visible: &["Alpha", "Gamma"],
                    key_columns: 1,
                    batch_keys: 3,
                    recheck_rows: &[0, 1, 1],
                    label_checks: 2,
                },
            )
            .await?;
            fixture.close()?;
        }
        Ok(())
    }
}

mod bytes_key {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        not(feature = "_mssql"),
        graphql_entity(table = "bytes_key_labels", plural = "BytesKeyLabels", auth = "none")
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            table = "bytes_key_labels",
            plural = "BytesKeyLabels",
            auth = "none",
            schema_policy = "external_writable"
        )
    )]
    pub struct BytesKeyLabel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: Vec<u8>,
        pub catalog_id: String,
        #[graphql_orm(read_policy = "label.read")]
        pub label: String,
    }

    searched_catalog!(
        BytesKeyCatalog,
        BytesKeyLabel,
        "BytesKeyLabel",
        "bytes_key_catalogs",
        "BytesKeyCatalogs",
        CreateBytesKeyCatalogInput
    );

    #[tokio::test]
    async fn search_relation_policy_cache_separates_bytes_target_keys() -> TestResult {
        let fixture = Fixture::open(
            &[BytesKeyCatalog::metadata(), BytesKeyLabel::metadata()],
            "bytes_key_catalogs",
            "bytes_key_labels",
            "id VARBINARY(16) PRIMARY KEY",
        )
        .await?;
        seed_catalogs(&fixture.db, &["Alpha", "Beta", "Gamma", "Delta"]).await?;
        // Keys that a raw text reading would truncate at NUL or fail to decode.
        for (id, catalog_id, label) in [
            (vec![0x00, 0x01], "Alpha", "public alpha"),
            (vec![0x00, 0x02], "Beta", "restricted beta"),
            (vec![0xff, 0xfe], "gamma", "restricted gamma"),
            (vec![0xff, 0xfd], "delta", "public delta"),
        ] {
            BytesKeyLabel::insert(
                &fixture.db,
                CreateBytesKeyLabelInput {
                    id,
                    catalog_id: catalog_id.to_owned(),
                    label: label.to_owned(),
                },
            )
            .await?;
        }
        #[cfg(not(feature = "_mssql"))]
        BytesKeyCatalog::rebuild_search_index(&fixture.db).await?;

        let (db, checks, observed) = fixture.guarded::<BytesKeyLabel>("BytesKeyLabel");
        assert_search(
            schema_builder(db).finish(),
            &checks,
            &observed,
            Expected {
                root: "bytesKeyCatalogsSearch",
                label_table: "bytes_key_labels",
                visible: &["Alpha", "Delta"],
                key_columns: 1,
                batch_keys: 4,
                recheck_rows: &[1, 1, 1],
                label_checks: 4,
            },
        )
        .await?;
        fixture.close()
    }
}

mod composite_key {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        not(feature = "_mssql"),
        graphql_entity(
            table = "composite_key_labels",
            plural = "CompositeKeyLabels",
            auth = "none",
            default_sort = "region ASC, number ASC"
        )
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            table = "composite_key_labels",
            plural = "CompositeKeyLabels",
            auth = "none",
            default_sort = "region ASC, number ASC",
            schema_policy = "external_writable"
        )
    )]
    pub struct CompositeKeyLabel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub region: String,
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub number: i64,
        pub catalog_id: String,
        #[graphql_orm(read_policy = "label.read")]
        pub label: String,
    }

    searched_catalog!(
        CompositeKeyCatalog,
        CompositeKeyLabel,
        "CompositeKeyLabel",
        "composite_key_catalogs",
        "CompositeKeyCatalogs",
        CreateCompositeKeyCatalogInput
    );

    #[tokio::test]
    async fn search_relation_policy_cache_separates_composite_target_keys() -> TestResult {
        let fixture = Fixture::open(
            &[
                CompositeKeyCatalog::metadata(),
                CompositeKeyLabel::metadata(),
            ],
            "composite_key_catalogs",
            "composite_key_labels",
            "region NVARCHAR(32) NOT NULL, number BIGINT NOT NULL, \
             PRIMARY KEY (region, number)",
        )
        .await?;
        seed_catalogs(&fixture.db, &["Alpha", "Beta", "Gamma", "Delta"]).await?;
        // Allowed and denied rows form a checkerboard: each allowed row shares
        // its region with one denied row and its number with the other, so a
        // cache key that dropped either part would withhold an allowed hit.
        // Composite repository inserts need an entity policy, so seed with SQL.
        fixture
            .execute(
                "INSERT INTO composite_key_labels (region, number, catalog_id, label) VALUES \
                    ('north', 1, 'Alpha', 'public alpha'), \
                    ('north', 2, 'Beta', 'restricted beta'), \
                    ('south', 1, 'gamma', 'restricted gamma'), \
                    ('south', 2, 'delta', 'public delta')",
            )
            .await?;
        #[cfg(not(feature = "_mssql"))]
        CompositeKeyCatalog::rebuild_search_index(&fixture.db).await?;

        let (db, checks, observed) = fixture.guarded::<CompositeKeyLabel>("CompositeKeyLabel");
        assert_search(
            schema_builder(db).finish(),
            &checks,
            &observed,
            Expected {
                root: "compositeKeyCatalogsSearch",
                label_table: "composite_key_labels",
                visible: &["Alpha", "Delta"],
                key_columns: 2,
                batch_keys: 4,
                recheck_rows: &[1, 1, 1],
                label_checks: 4,
            },
        )
        .await?;
        fixture.close()
    }
}
