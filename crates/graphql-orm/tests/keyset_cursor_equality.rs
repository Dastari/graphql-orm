//! Keyset traversal must visit every row exactly once or fail with a clear error
//! whenever a cursor value does not compare equal to the stored value (#1525).

#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]

#[cfg(feature = "_mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::graphql::orm::AuthorizedKeysetEntity;
use graphql_orm::graphql::pagination::{KeysetValue, decode_keyset_cursor, encode_keyset_cursor};
use graphql_orm::prelude::*;
use graphql_orm::rust_decimal::Decimal;
use graphql_orm::uuid::Uuid;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);

impl ReadQueryObserver for Capture {
    fn on_read(&self, sql: &str, _rows: usize) {
        self.0.lock().unwrap().push(sql.to_string());
    }
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyset_uuid_items",
        plural = "KeysetUuidItems",
        keyset = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyset_uuid_items",
        plural = "KeysetUuidItems",
        keyset = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "keyset_uuid_items",
        plural = "KeysetUuidItems",
        keyset = "id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
struct KeysetUuidItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: Uuid,
    #[filterable(type = "number")]
    scope: i64,
    #[sortable]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyset_text_items",
        plural = "KeysetTextItems",
        keyset = "label asc, id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyset_text_items",
        plural = "KeysetTextItems",
        keyset = "label asc, id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "keyset_text_items",
        plural = "KeysetTextItems",
        keyset = "label asc, id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
struct KeysetTextItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "number")]
    scope: i64,
    #[filterable(type = "string")]
    #[sortable]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyset_typed_items",
        plural = "KeysetTypedItems",
        keyset = "flag asc, id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyset_typed_items",
        plural = "KeysetTypedItems",
        keyset = "flag asc, id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "keyset_typed_items",
        plural = "KeysetTypedItems",
        keyset = "flag asc, id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
struct KeysetTypedItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "number")]
    scope: i64,
    #[sortable]
    flag: bool,
    #[sortable]
    rank: i64,
    #[sortable]
    ratio32: f32,
    #[sortable]
    ratio64: f64,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyset_decimal_tx_items",
        plural = "KeysetDecimalTxItems",
        keyset = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyset_decimal_tx_items",
        plural = "KeysetDecimalTxItems",
        keyset = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "keyset_decimal_tx_items",
        plural = "KeysetDecimalTxItems",
        keyset = "id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
struct KeysetDecimalTxItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "number")]
    scope: i64,
    #[graphql_orm(decimal(precision = 18, scale = 2))]
    #[sortable]
    amount: Decimal,
}

#[cfg(feature = "_mssql")]
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "mssql",
    table = "keyset_declared_varchar_items",
    plural = "KeysetDeclaredVarcharItems",
    keyset = "label asc, id asc",
    auth = "none",
    schema_policy = "external_writable"
)]
struct DeclaredVarcharItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false, mssql_type = "VARCHAR(40)")]
    #[sortable]
    id: String,
    #[filterable(type = "number")]
    scope: i64,
    #[graphql_orm(mssql_type = "VARCHAR(40)")]
    #[filterable(type = "string")]
    #[sortable]
    label: String,
}

#[cfg(feature = "_mssql")]
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "mssql",
    table = "keyset_declared_char_items",
    plural = "KeysetDeclaredCharItems",
    keyset = "label asc, id asc",
    auth = "none",
    schema_policy = "external_writable"
)]
struct DeclaredCharItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false, mssql_type = "CHAR(8)")]
    #[sortable]
    id: String,
    #[filterable(type = "number")]
    scope: i64,
    #[graphql_orm(mssql_type = "CHAR(8)")]
    #[filterable(type = "string")]
    #[sortable]
    label: String,
}

#[cfg(feature = "postgres")]
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "postgres",
    table = "keyset_date_text_items",
    plural = "KeysetDateTextItems",
    keyset = "recorded_at asc, id asc",
    auth = "none"
)]
struct KeysetDateTextItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[filterable(type = "number")]
    scope: i64,
    #[filterable(type = "date")]
    #[sortable]
    recorded_at: String,
}

#[cfg(feature = "sqlite")]
schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [KeysetUuidItem, KeysetTextItem, KeysetTypedItem, KeysetDecimalTxItem]
}
#[cfg(feature = "postgres")]
schema_roots! {
    backend: "postgres",
    query_custom_ops: [],
    entities: [KeysetUuidItem, KeysetTextItem, KeysetTypedItem, KeysetDecimalTxItem, KeysetDateTextItem]
}
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    query_custom_ops: [],
    entities: [KeysetUuidItem, KeysetTextItem, KeysetTypedItem, KeysetDecimalTxItem, DeclaredVarcharItem, DeclaredCharItem]
}

struct Owned {
    db: Database,
    #[cfg(feature = "postgres")]
    owner: owned_postgres::OwnedPostgres,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Owned {
    async fn start() -> Self {
        #[cfg(feature = "sqlite")]
        return Self {
            db: Database::connect_sqlite("sqlite::memory:").await.unwrap(),
        };
        #[cfg(feature = "postgres")]
        {
            let owner = owned_postgres::OwnedPostgres::start("keyset-cursor-eq").unwrap();
            let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&owner.url)
                .await
                .unwrap();
            Self {
                db: Database::new(pool),
                owner,
            }
        }
        #[cfg(feature = "_mssql")]
        {
            let owner = owned_mssql::OwnedSqlServer::start().await.unwrap();
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &owner.connection_string,
            )
            .await
            .unwrap();
            Self {
                db: Database::builder(pool)
                    .schema_policy(SchemaPolicy::ExternalWritable)
                    .build(),
                owner,
            }
        }
    }

    #[allow(unused_mut)]
    fn finish(mut self) {
        #[cfg(not(feature = "sqlite"))]
        self.owner.cleanup().unwrap();
    }
}

async fn execute(db: &Database, sql: &str) {
    for stmt in sql.split(';') {
        let stmt = stmt.trim();
        if stmt.is_empty() {
            continue;
        }
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), stmt, &[])
            .await
            .unwrap();
    }
}

enum TraversalOutcome {
    Visited(Vec<String>),
    Failed(String),
}

async fn traverse_connection<T>(
    size: i64,
    backward: bool,
    mut fetch: impl AsyncFnMut(KeysetConnectionInput) -> Result<Connection<T>, String>,
    id_of: impl Fn(&T) -> String,
) -> TraversalOutcome {
    let mut seen = Vec::new();
    let mut cursor = None;
    for step in 0..32 {
        let input = if backward {
            KeysetConnectionInput {
                last: Some(size),
                before: cursor,
                ..Default::default()
            }
        } else {
            KeysetConnectionInput {
                first: Some(size),
                after: cursor,
                ..Default::default()
            }
        };
        let page = match fetch(input).await {
            Ok(page) => page,
            Err(err) => return TraversalOutcome::Failed(err),
        };
        let ids: Vec<String> = page.edges.iter().map(|e| id_of(&e.node)).collect();
        let (more, opposite) = if backward {
            seen.splice(0..0, ids);
            cursor = page.page_info.start_cursor;
            (
                page.page_info.has_previous_page,
                page.page_info.has_next_page,
            )
        } else {
            seen.extend(ids);
            cursor = page.page_info.end_cursor;
            (
                page.page_info.has_next_page,
                page.page_info.has_previous_page,
            )
        };
        if step == 0 {
            assert!(
                !opposite,
                "first page without a cursor must report opposite=false"
            );
        } else if !page.edges.is_empty() {
            assert!(
                opposite,
                "outward-ordered opposite-side probe must find rows behind page {step}"
            );
        }
        if !more {
            return TraversalOutcome::Visited(seen);
        }
        assert!(
            step < 31,
            "keyset traversal looped instead of ending or failing; seen={seen:?}"
        );
    }
    unreachable!()
}

async fn traverse_scan<T, F>(
    db: &Database,
    filter: &F,
    size: i64,
    id_of: impl Fn(&T) -> String,
) -> TraversalOutcome
where
    T: AuthorizedKeysetEntity + FromSqlRow<DefaultBackend> + Clone + Send + Sync + 'static,
    F: graphql_orm::graphql::orm::DatabaseFilter + Send + Sync,
{
    let mut seen = Vec::new();
    let mut after = None;
    for step in 0..32 {
        let page = match EntityQuery::<T>::new()
            .filter(filter)
            .fetch_authorized_scan(
                db,
                None,
                None,
                AuthorizedScanInput {
                    limit: Some(size),
                    after,
                    ..Default::default()
                },
            )
            .await
        {
            Ok(page) => page,
            Err(err) => return TraversalOutcome::Failed(err.message),
        };
        seen.extend(page.nodes.iter().map(&id_of));
        after = page.page_info.continuation;
        if after.is_none() {
            return TraversalOutcome::Visited(seen);
        }
        assert!(
            step < 31,
            "authorized scan looped instead of ending or failing; seen={seen:?}"
        );
    }
    unreachable!()
}

fn assert_failed(outcome: TraversalOutcome, context: &str) {
    match outcome {
        TraversalOutcome::Failed(_) => {}
        TraversalOutcome::Visited(seen) => {
            panic!("{context}: expected traversal to fail clearly, but visited {seen:?}");
        }
    }
}

fn assert_exact_once(outcome: TraversalOutcome, expected: &[&str], context: &str) {
    match outcome {
        TraversalOutcome::Failed(err) => {
            panic!("{context}: expected full traversal, got error: {err}")
        }
        TraversalOutcome::Visited(seen) => {
            let unique: BTreeSet<&str> = seen.iter().map(|s| s.trim_end()).collect();
            let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
            assert_eq!(
                seen.len(),
                expected.len(),
                "{context}: traversal visited {} rows instead of {} (seen={seen:?})",
                seen.len(),
                expected.len()
            );
            assert_eq!(
                unique, expected_set,
                "{context}: traversal set mismatch (seen={seen:?})"
            );
        }
    }
}

#[allow(dead_code)]
fn typed_column(api_name: &str) -> &'static str {
    KeysetTypedItem::KEYSET_FIELDS
        .iter()
        .find(|f| f.api_name == api_name)
        .unwrap()
        .column
}

#[allow(dead_code)]
fn text_column(api_name: &str) -> &'static str {
    KeysetTextItem::KEYSET_FIELDS
        .iter()
        .find(|f| f.api_name == api_name)
        .unwrap()
        .column
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod runtime_helpers {
    use super::*;
    use graphql_orm::graphql::orm::{
        CollectionId, FieldId, RelationCardinality, RelationId, RelationKeyPair, RuntimeCollection,
        RuntimeField, RuntimeNullPlacement, RuntimeOrder, RuntimeOrderDirection, RuntimeOrderInput,
        RuntimeOrderTerm, RuntimePageRequest, RuntimeQueryLimits, RuntimeRelation,
        RuntimeRelationLimits, RuntimeRelationSelection, RuntimeRelationValue,
        RuntimeScalarOperator, RuntimeSchema, RuntimeValue, RuntimeValueKind,
        ValidatedRuntimeSchema,
    };

    pub fn make_field(id: &str, column: &str, value_kind: RuntimeValueKind) -> RuntimeField {
        RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: FieldId::new(id).unwrap(),
            api_name: id.to_string(),
            physical_column: column.to_string(),
            value_kind,
            nullable: false,
            unique: false,
            filterable: true,
            sortable: true,
            generated: false,
            default: None,
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        }
    }

    pub struct RuntimeFixture {
        pub schema: ValidatedRuntimeSchema,
        pub collection: graphql_orm::graphql::orm::RuntimeCollectionHandle,
        pub scopes: graphql_orm::graphql::orm::RuntimeCollectionHandle,
        pub relation: graphql_orm::graphql::orm::RuntimeRelationHandle,
    }

    impl RuntimeFixture {
        pub fn build(table: &str, fields: Vec<RuntimeField>, default_order_field: &str) -> Self {
            let scope_id = FieldId::new("scope_id").unwrap();
            let items_col = RuntimeCollection {
                node_identity: None,
                live_subscriptions: None,
                description: None,
                classification: None,
                id: CollectionId::new("items").unwrap(),
                api_type_name: "Item".to_string(),
                api_plural_name: "Items".to_string(),
                physical_table: table.to_string(),
                primary_key: vec![FieldId::new("id").unwrap()],
                append_only: false,
                retention_purge: false,
                fields,
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![RuntimeOrderTerm {
                    field: FieldId::new(default_order_field).unwrap(),
                    direction: RuntimeOrderDirection::Asc,
                }],
                label_fields: vec![],
                search: None,
            };
            let scopes_col = RuntimeCollection {
                node_identity: None,
                live_subscriptions: None,
                description: None,
                classification: None,
                id: CollectionId::new("scopes").unwrap(),
                api_type_name: "Scope".to_string(),
                api_plural_name: "Scopes".to_string(),
                physical_table: "keyset_eq_scopes".to_string(),
                primary_key: vec![scope_id.clone()],
                append_only: false,
                retention_purge: false,
                fields: vec![make_field(
                    "scope_id",
                    "scope_id",
                    RuntimeValueKind::Integer,
                )],
                relations: vec![RuntimeRelation {
                    description: None,
                    classification: None,
                    export: None,
                    id: RelationId::new("scope_items").unwrap(),
                    api_name: "scopeItems".to_string(),
                    target: CollectionId::new("items").unwrap(),
                    key_pairs: vec![RelationKeyPair {
                        source: scope_id.clone(),
                        target: FieldId::new("scope").unwrap(),
                    }],
                    cardinality: RelationCardinality::Many,
                    enforce_foreign_key: false,
                    on_delete: None,
                    join: None,
                }],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![RuntimeOrderTerm {
                    field: scope_id,
                    direction: RuntimeOrderDirection::Asc,
                }],
                label_fields: vec![],
                search: None,
            };
            let schema = RuntimeSchema {
                repository_only: false,
                format_version: 1,
                collections: vec![items_col, scopes_col],
            }
            .validate()
            .unwrap();
            let collection = schema
                .resolve_collection(&CollectionId::new("items").unwrap())
                .unwrap();
            let scopes = schema
                .resolve_collection(&CollectionId::new("scopes").unwrap())
                .unwrap();
            let relation = schema
                .resolve_relation(&scopes, &RelationId::new("scope_items").unwrap())
                .unwrap();
            Self {
                schema,
                collection,
                scopes,
                relation,
            }
        }

        pub fn field(&self, name: &str) -> graphql_orm::graphql::orm::RuntimeFieldHandle {
            self.schema
                .resolve_field(&self.collection, &FieldId::new(name).unwrap())
                .unwrap()
        }

        pub fn order(&self, terms: &[(&str, RuntimeOrderDirection)]) -> RuntimeOrder {
            let inputs = terms
                .iter()
                .map(|(name, dir)| RuntimeOrderInput {
                    field: self.field(name),
                    direction: *dir,
                    nulls: RuntimeNullPlacement::Last,
                })
                .collect();
            self.schema
                .runtime_order(
                    &self.collection,
                    Some(inputs),
                    RuntimeQueryLimits::default(),
                )
                .unwrap()
        }

        pub async fn traverse(
            &self,
            db: &Database,
            order: &RuntimeOrder,
            size: i64,
            backward: bool,
            related: bool,
            id_extractor: impl Fn(
                &graphql_orm::graphql::orm::RuntimeRecord,
                &graphql_orm::graphql::orm::RuntimeFieldHandle,
            ) -> String,
        ) -> TraversalOutcome {
            let limits = RuntimeQueryLimits::default();
            let id_field = self.field("id");
            let projection = self
                .schema
                .resolve_projection(&self.collection, std::slice::from_ref(&id_field))
                .unwrap();
            let mut seen = Vec::new();
            let mut cursor = None;
            for step in 0..32 {
                let page_req = if backward {
                    RuntimePageRequest::last(size, cursor)
                } else {
                    RuntimePageRequest::first(size, cursor)
                };
                let conn = if related {
                    let scope_key = self
                        .schema
                        .resolve_field(&self.scopes, &FieldId::new("scope_id").unwrap())
                        .unwrap();
                    let only_scope = self
                        .schema
                        .runtime_compare(
                            &self.scopes,
                            &scope_key,
                            RuntimeScalarOperator::Eq,
                            RuntimeValue::Integer(1),
                            limits,
                        )
                        .unwrap();
                    let parent_req = self
                        .schema
                        .runtime_read_request_with_relation_keys(
                            &self.scopes,
                            &self
                                .schema
                                .resolve_projection(&self.scopes, &[scope_key])
                                .unwrap(),
                            Some(only_scope),
                            self.schema
                                .runtime_order(&self.scopes, None, limits)
                                .unwrap(),
                            RuntimePageRequest::first(5, None),
                            false,
                            std::slice::from_ref(&self.relation),
                            limits,
                        )
                        .unwrap();
                    let parents = db
                        .execute_runtime_anchored_read(&parent_req, None)
                        .await
                        .unwrap()
                        .relation_parents(&self.relation)
                        .unwrap();
                    let batch_req = self
                        .schema
                        .runtime_relation_batch_request(
                            &self.relation,
                            parents,
                            &projection,
                            None,
                            order.clone(),
                            RuntimeRelationSelection::ToMany {
                                pages: vec![page_req],
                                include_count: false,
                            },
                            RuntimeRelationLimits::default(),
                        )
                        .unwrap();
                    let mut batch = match db.execute_runtime_relation_batch(&batch_req, None).await
                    {
                        Ok(batch) => batch,
                        Err(err) => return TraversalOutcome::Failed(format!("{err:?}")),
                    };
                    let RuntimeRelationValue::ToMany(page) = batch.results.remove(0).value else {
                        panic!("expected to-many relation result");
                    };
                    page
                } else {
                    let filter = self
                        .schema
                        .runtime_compare(
                            &self.collection,
                            &self.field("scope"),
                            RuntimeScalarOperator::Eq,
                            RuntimeValue::Integer(1),
                            limits,
                        )
                        .unwrap();
                    let req = self
                        .schema
                        .runtime_read_request(
                            &self.collection,
                            &projection,
                            Some(filter),
                            order.clone(),
                            page_req,
                            false,
                            limits,
                        )
                        .unwrap();
                    match db.execute_runtime_read(&req, None).await {
                        Ok(conn) => conn,
                        Err(err) => return TraversalOutcome::Failed(format!("{err:?}")),
                    }
                };
                let ids: Vec<String> = conn
                    .edges
                    .iter()
                    .map(|e| id_extractor(&e.node, &id_field))
                    .collect();
                let more = if backward {
                    seen.splice(0..0, ids);
                    cursor = conn.page_info.start_cursor;
                    conn.page_info.has_previous_page
                } else {
                    seen.extend(ids);
                    cursor = conn.page_info.end_cursor;
                    conn.page_info.has_next_page
                };
                if !more {
                    return TraversalOutcome::Visited(seen);
                }
                assert!(
                    step < 31,
                    "runtime traversal looped instead of ending or failing; seen={seen:?}"
                );
            }
            unreachable!()
        }
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_uppercase_uuid_traversals_never_end_early_or_loop() {
    use graphql_orm::graphql::orm::{RuntimeOrderDirection, RuntimeValueKind};

    let owned = Owned::start().await;
    let db = owned
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 1, 100));
    execute(
        &db,
        "CREATE TABLE keyset_eq_scopes (scope_id INTEGER NOT NULL PRIMARY KEY);
         INSERT INTO keyset_eq_scopes (scope_id) VALUES (1);
         CREATE TABLE keyset_uuid_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             label TEXT NOT NULL
         );
         INSERT INTO keyset_uuid_items (id, scope, label) VALUES
             ('00000000-0000-0000-0000-00000000000A', 1, 'a'),
             ('00000000-0000-0000-0000-00000000000B', 1, 'b'),
             ('00000000-0000-0000-0000-00000000000C', 1, 'c');",
    )
    .await;

    let filter = KeysetUuidItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };

    for backward in [false, true] {
        // 1. Generated keyset page
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetUuidItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.to_string(),
        )
        .await;
        assert_failed(out, &format!("sqlite uuid generated backward={backward}"));

        // 2. Transaction keyset page
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                let f = filter.clone();
                db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(
                        async move { tx.keyset_connection_page::<KeysetUuidItem>(f, input).await },
                    )
                })
                .await
                .map_err(|e| format!("{e:?}"))
            },
            |row| row.id.to_string(),
        )
        .await;
        assert_failed(out, &format!("sqlite uuid transaction backward={backward}"));
    }

    // 3. Authorized scan
    let scan_out =
        traverse_scan::<KeysetUuidItem, _>(&db, &filter, 1, |row| row.id.to_string()).await;
    assert_failed(scan_out, "sqlite uuid scan");

    // 4 & 5. Runtime-schema and relation pages
    let rt = runtime_helpers::RuntimeFixture::build(
        "keyset_uuid_items",
        vec![
            runtime_helpers::make_field("id", "id", RuntimeValueKind::Uuid),
            runtime_helpers::make_field("scope", "scope", RuntimeValueKind::Integer),
            runtime_helpers::make_field("label", "label", RuntimeValueKind::String),
        ],
        "id",
    );
    let order = rt.order(&[("id", RuntimeOrderDirection::Asc)]);
    for backward in [false, true] {
        for related in [false, true] {
            let out = rt
                .traverse(&db, &order, 1, backward, related, |rec, f| {
                    rec.uuid(f).unwrap().to_string()
                })
                .await;
            assert_failed(
                out,
                &format!("sqlite uuid runtime backward={backward} related={related}"),
            );
        }
    }

    owned.finish();
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_non_canonical_datetime_bool_float_and_affinity_never_end_early_or_loop() {
    use graphql_orm::graphql::orm::{RuntimeOrderDirection, RuntimeValueKind};

    let owned = Owned::start().await;
    let db = owned
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 1, 100));

    // A. Non-canonical RFC3339 date/time text in runtime-schema & relation pages
    execute(
        &db,
        "CREATE TABLE keyset_eq_scopes (scope_id INTEGER NOT NULL PRIMARY KEY);
         INSERT INTO keyset_eq_scopes (scope_id) VALUES (1);
         CREATE TABLE keyset_dt_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             occurred_at TEXT NOT NULL
         );
         INSERT INTO keyset_dt_items (id, scope, occurred_at) VALUES
             ('a', 1, '2024-01-01T00:00:00Z'),
             ('b', 1, '2024-01-01T00:00:01.000Z'),
             ('c', 1, '2024-01-01T02:00:02+02:00');",
    )
    .await;
    let rt_dt = runtime_helpers::RuntimeFixture::build(
        "keyset_dt_items",
        vec![
            runtime_helpers::make_field("id", "id", RuntimeValueKind::String),
            runtime_helpers::make_field("scope", "scope", RuntimeValueKind::Integer),
            runtime_helpers::make_field("occurred_at", "occurred_at", RuntimeValueKind::DateTime),
        ],
        "occurred_at",
    );
    let dt_order = rt_dt.order(&[
        ("occurred_at", RuntimeOrderDirection::Asc),
        ("id", RuntimeOrderDirection::Asc),
    ]);
    for backward in [false, true] {
        for related in [false, true] {
            let out = rt_dt
                .traverse(&db, &dt_order, 1, backward, related, |rec, f| {
                    rec.string(f).unwrap().to_string()
                })
                .await;
            assert_failed(
                out,
                &format!("sqlite datetime runtime backward={backward} related={related}"),
            );
        }
    }

    // B. Boolean stored as 2/-1 and f32 precision loss (0.1_f64), each with healthy other columns.
    execute(
        &db,
        "CREATE TABLE keyset_typed_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             flag INTEGER NOT NULL,
             rank INTEGER NOT NULL,
             ratio32 REAL NOT NULL,
             ratio64 REAL NOT NULL
         );
         INSERT INTO keyset_typed_items (id, scope, flag, rank, ratio32, ratio64) VALUES
             ('a', 1, -1, 1, 0.1, 1.0),
             ('b', 1,  2, 2, 0.2, 2.0),
             ('c', 1,  1, 3, 0.3, 3.0);",
    )
    .await;
    let filter = KeysetTypedItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let expected = ["a", "b", "c"];
    for (name, order) in [
        (
            "bool_2_neg1",
            vec![KeysetOrderColumn::asc(typed_column("flag"))],
        ),
        (
            "f32_truncation",
            vec![KeysetOrderColumn::asc(typed_column("ratio32"))],
        ),
    ] {
        for backward in [false, true] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<KeysetTypedItem>::new()
                        .filter(&filter)
                        .fetch_authorized_keyset_connection_with_order(
                            &db,
                            None,
                            None,
                            input,
                            Some(order.clone()),
                        )
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_failed(out, &format!("sqlite {name} backward={backward}"));
        }
    }

    // Scan on bool with 2/-1
    let scan_out = traverse_scan::<KeysetTypedItem, _>(&db, &filter, 1, |row| row.id.clone()).await;
    assert_failed(scan_out, "sqlite bool scan");

    // Dynamic storage-class mismatch: TEXT stored in an integer keyset column must fail.
    execute(&db, "DROP TABLE keyset_typed_items").await;
    execute(
        &db,
        "CREATE TABLE keyset_typed_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             flag INTEGER NOT NULL,
             rank TEXT NOT NULL,
             ratio32 REAL NOT NULL,
             ratio64 REAL NOT NULL
         );
         INSERT INTO keyset_typed_items (id, scope, flag, rank, ratio32, ratio64) VALUES
             ('a', 1, 0, '1', 0.25, 1.0),
             ('b', 1, 1, '2', 0.5,  2.0),
             ('c', 1, 1, '3', 1.5,  3.0);",
    )
    .await;
    let rank_order = vec![KeysetOrderColumn::asc(typed_column("rank"))];
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTypedItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection_with_order(
                        &db,
                        None,
                        None,
                        input,
                        Some(rank_order.clone()),
                    )
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_failed(
            out,
            &format!("sqlite int_text_affinity backward={backward}"),
        );
    }

    // Healthy integers stored in a REAL column (exact in f64) and exact f32 values
    // must traverse every row once without false refusal.
    execute(&db, "DROP TABLE keyset_typed_items").await;
    execute(
        &db,
        "CREATE TABLE keyset_typed_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             flag INTEGER NOT NULL,
             rank INTEGER NOT NULL,
             ratio32 REAL NOT NULL,
             ratio64 REAL NOT NULL
         );
         INSERT INTO keyset_typed_items (id, scope, flag, rank, ratio32, ratio64) VALUES
             ('a', 1, 0, 1, 0.25, 1),
             ('b', 1, 1, 2, 0.5,  42),
             ('c', 1, 1, 3, 1.5,  9007199254740992);",
    )
    .await;
    for (name, order) in [
        (
            "sqlite_exact_f32",
            vec![
                KeysetOrderColumn::asc(typed_column("ratio32")),
                KeysetOrderColumn::asc(typed_column("id")),
            ],
        ),
        (
            "sqlite_int_in_real",
            vec![
                KeysetOrderColumn::asc(typed_column("ratio64")),
                KeysetOrderColumn::asc(typed_column("id")),
            ],
        ),
    ] {
        for backward in [false, true] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<KeysetTypedItem>::new()
                        .filter(&filter)
                        .fetch_authorized_keyset_connection_with_order(
                            &db,
                            None,
                            None,
                            input,
                            Some(order.clone()),
                        )
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_exact_once(out, &expected, &format!("{name} backward={backward}"));
        }
    }

    // Actual SQLITE_INTEGER storage class decoded as f64: exact integers (1, 42, 2^53)
    // must traverse every row once, while 2^53 + 1 (precision loss) must fail clearly.
    #[derive(Clone, Debug)]
    struct SqliteIntInFloatItem {
        id: String,
        score: f64,
    }
    impl DatabaseEntity for SqliteIntInFloatItem {
        const TABLE_NAME: &'static str = "keyset_sqlite_int_float";
        const PLURAL_NAME: &'static str = "KeysetSqliteIntFloats";
        const PRIMARY_KEY: &'static str = "id";
        const DEFAULT_SORT: &'static str = "score ASC, id ASC";
        fn column_names() -> &'static [&'static str] {
            &["id", "score"]
        }
    }
    impl DatabaseSearchSchema for SqliteIntInFloatItem {}
    impl DatabaseSchema for SqliteIntInFloatItem {
        fn columns() -> &'static [ColumnDef] {
            &[]
        }
        fn indexes() -> &'static [IndexDef] {
            &[]
        }
        fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
            &[]
        }
    }
    impl EntityRelations for SqliteIntInFloatItem {
        fn relation_metadata() -> &'static [RelationMetadata] {
            &[]
        }
    }
    impl Entity for SqliteIntInFloatItem {
        fn entity_name() -> &'static str {
            "SqliteIntInFloatItem"
        }
        fn metadata() -> &'static EntityMetadata {
            KeysetTextItem::metadata()
        }
        fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
            &[]
        }
    }
    impl FromSqlRow<DefaultBackend> for SqliteIntInFloatItem {
        fn from_row(row: &<DefaultBackend as OrmBackend>::Row) -> graphql_orm::Result<Self> {
            use graphql_orm::sqlx::Row;
            Ok(Self {
                id: row.try_get("id")?,
                score: row.try_get_unchecked("score")?,
            })
        }
    }
    impl AuthorizedKeysetEntity for SqliteIntInFloatItem {
        const KEYSET_ORDER: &'static [KeysetOrderColumn] = &[
            KeysetOrderColumn::asc("score").not_null(),
            KeysetOrderColumn::asc("id").not_null(),
        ];
        const KEYSET_FINGERPRINT: &'static str = "sqlite-int-in-float";
        const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] = &[
            KeysetCursorField {
                column: "score",
                api_name: "score",
                read_policy: None,
                graphql_readable: true,
            },
            KeysetCursorField {
                column: "id",
                api_name: "id",
                read_policy: None,
                graphql_readable: true,
            },
        ];
        fn keyset_values(&self) -> Vec<KeysetValue> {
            vec![
                KeysetValue::Float(self.score),
                KeysetValue::String(self.id.clone()),
            ]
        }
    }
    execute(
        &db,
        "CREATE TABLE keyset_sqlite_int_float (
             id TEXT NOT NULL PRIMARY KEY,
             score NUMERIC NOT NULL
         );
         INSERT INTO keyset_sqlite_int_float (id, score) VALUES
             ('a', 1),
             ('b', 42),
             ('c', 9007199254740992);",
    )
    .await;
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<SqliteIntInFloatItem>::new()
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["a", "b", "c"],
            &format!("sqlite integer storage class exact in f64 backward={backward}"),
        );
    }
    execute(
        &db,
        "INSERT INTO keyset_sqlite_int_float (id, score) VALUES ('d', 9007199254740993)",
    )
    .await;
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<SqliteIntInFloatItem>::new()
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_failed(
            out,
            &format!("sqlite integer storage class >2^53 in f64 backward={backward}"),
        );
    }

    // Healthy COLLATE NOCASE on SQLite must still visit every row once.
    execute(
        &db,
        "CREATE TABLE keyset_text_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             label TEXT COLLATE NOCASE NOT NULL
         );
         INSERT INTO keyset_text_items (id, scope, label) VALUES
             ('1', 1, 'alpha'),
             ('2', 1, 'Beta'),
             ('3', 1, 'gamma');",
    )
    .await;
    let text_filter = KeysetTextItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTextItem>::new()
                    .filter(&text_filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3"],
            &format!("sqlite nocase backward={backward}"),
        );
    }

    owned.finish();
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn postgres_char_n_traversals_never_end_early_or_loop() {
    use graphql_orm::graphql::orm::{RuntimeOrderDirection, RuntimeValueKind};

    let owned = Owned::start().await;
    let db = owned
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 1, 100));
    execute(
        &db,
        "CREATE TABLE keyset_eq_scopes (scope_id BIGINT NOT NULL PRIMARY KEY);
         INSERT INTO keyset_eq_scopes (scope_id) VALUES (1);
         CREATE TABLE keyset_text_items (
             id CHAR(8) NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label CHAR(8) NOT NULL
         );
         INSERT INTO keyset_text_items (id, scope, label) VALUES
             ('a', 1, 'l'),
             ('b', 1, 'l'),
             ('c', 1, 'm'),
             ('d', 1, 'n');",
    )
    .await;

    let expected = ["a", "b", "c", "d"];
    let filter = KeysetTextItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };

    for backward in [false, true] {
        // 1. Generated pages (both default label asc, id asc AND label desc)
        for order in [
            None,
            Some(vec![KeysetOrderColumn::asc(text_column("label"))]),
            Some(vec![KeysetOrderColumn::desc(text_column("label"))]),
        ] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<KeysetTextItem>::new()
                        .filter(&filter)
                        .fetch_authorized_keyset_connection_with_order(
                            &db,
                            None,
                            None,
                            input,
                            order.clone(),
                        )
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_exact_once(
                out,
                &expected,
                &format!("pg char(8) generated order={order:?} backward={backward}"),
            );
        }

        // 2. Transaction pages
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                let f = filter.clone();
                db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(
                        async move { tx.keyset_connection_page::<KeysetTextItem>(f, input).await },
                    )
                })
                .await
                .map_err(|e| format!("{e:?}"))
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &expected,
            &format!("pg char(8) transaction backward={backward}"),
        );
    }

    // 3. Scan
    let scan_out = traverse_scan::<KeysetTextItem, _>(&db, &filter, 1, |row| row.id.clone()).await;
    assert_exact_once(scan_out, &expected, "pg char(8) scan");

    // 4 & 5. Runtime-schema and relation pages
    let rt = runtime_helpers::RuntimeFixture::build(
        "keyset_text_items",
        vec![
            runtime_helpers::make_field("id", "id", RuntimeValueKind::String),
            runtime_helpers::make_field("scope", "scope", RuntimeValueKind::Integer),
            runtime_helpers::make_field("label", "label", RuntimeValueKind::String),
        ],
        "label",
    );
    for dir in [RuntimeOrderDirection::Asc, RuntimeOrderDirection::Desc] {
        let order = rt.order(&[("label", dir), ("id", RuntimeOrderDirection::Asc)]);
        for backward in [false, true] {
            for related in [false, true] {
                let out = rt
                    .traverse(&db, &order, 1, backward, related, |rec, f| {
                        rec.string(f).unwrap().to_string()
                    })
                    .await;
                assert_exact_once(
                    out,
                    &expected,
                    &format!(
                        "pg char(8) runtime dir={dir:?} backward={backward} related={related}"
                    ),
                );
            }
        }
    }

    // Also test CHAR(8) with control char < space ('a' vs 'a\n')
    execute(&db, "DELETE FROM keyset_text_items").await;
    execute(
        &db,
        "INSERT INTO keyset_text_items (id, scope, label) VALUES
         ('x', 1, 'a'), ('y', 1, E'a\\n'), ('z', 1, 'b')",
    )
    .await;
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTextItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["x", "y", "z"],
            &format!("pg char(8) control char backward={backward}"),
        );
    }

    owned.finish();
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn postgres_citext_and_floats_and_healthy_text_with_trailing_spaces() {
    let owned = Owned::start().await;
    let db = &owned.db;

    // A. citext ('a', 'B', 'c'): ORDER BY is case-insensitive, text comparison is case-sensitive.
    execute(db, "CREATE EXTENSION IF NOT EXISTS citext").await;
    execute(
        db,
        "CREATE TABLE keyset_text_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label CITEXT NOT NULL
         );
         INSERT INTO keyset_text_items (id, scope, label) VALUES
             ('1', 1, 'a'),
             ('2', 1, 'B'),
             ('3', 1, 'c');",
    )
    .await;
    let filter = KeysetTextItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTextItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection(db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3"],
            &format!("pg citext backward={backward}"),
        );
    }

    // B. Healthy TEXT with real trailing spaces must visit every row once (spaces preserved).
    // Clear cached statements on the pool before recreating the table with a different column type.
    execute(db, "DROP TABLE keyset_text_items").await;
    execute(db, "DISCARD PLANS").await;
    execute(
        db,
        "CREATE TABLE keyset_text_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label TEXT NOT NULL
         );
         INSERT INTO keyset_text_items (id, scope, label) VALUES
             ('1', 1, 'a'),
             ('2', 1, 'a '),
             ('3', 1, 'a  '),
             ('4', 1, 'b');",
    )
    .await;
    let fresh_pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&owned.owner.url)
        .await
        .unwrap();
    let fresh_db = Database::new(fresh_pool);
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTextItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection(&fresh_db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3", "4"],
            &format!("pg healthy text trailing spaces backward={backward}"),
        );
    }

    // B2. PostgreSQL NAME column must also traverse every row once without skipping.
    execute(&fresh_db, "DROP TABLE keyset_text_items").await;
    let name_pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&owned.owner.url)
        .await
        .unwrap();
    let name_db = Database::new(name_pool);
    execute(
        &name_db,
        "CREATE TABLE keyset_text_items (
             id NAME NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label NAME NOT NULL
         );
         INSERT INTO keyset_text_items (id, scope, label) VALUES
             ('1', 1, 'Alpha'),
             ('2', 1, 'beta'),
             ('3', 1, 'Gamma');",
    )
    .await;
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTextItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection(&name_db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3"],
            &format!("pg name column backward={backward}"),
        );
    }

    // B3. PostgreSQL ENUM, DOMAIN (over TEXT and CHAR(8)), date-filter String, and REAL (FLOAT4)
    // must all traverse every row once without false refusal.
    #[derive(Clone, Debug)]
    struct PgEnumDomainItem {
        id: String,
        _scope: i64,
        stage: String,
    }
    impl DatabaseEntity for PgEnumDomainItem {
        const TABLE_NAME: &'static str = "keyset_pg_custom_items";
        const PLURAL_NAME: &'static str = "KeysetPgCustomItems";
        const PRIMARY_KEY: &'static str = "id";
        const DEFAULT_SORT: &'static str = "stage ASC, id ASC";
        fn column_names() -> &'static [&'static str] {
            &["id", "scope", "stage"]
        }
    }
    impl DatabaseSearchSchema for PgEnumDomainItem {}
    impl DatabaseSchema for PgEnumDomainItem {
        fn columns() -> &'static [ColumnDef] {
            &[]
        }
        fn indexes() -> &'static [IndexDef] {
            &[]
        }
        fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
            &[]
        }
    }
    impl EntityRelations for PgEnumDomainItem {
        fn relation_metadata() -> &'static [RelationMetadata] {
            &[]
        }
    }
    impl Entity for PgEnumDomainItem {
        fn entity_name() -> &'static str {
            "PgEnumDomainItem"
        }
        fn metadata() -> &'static EntityMetadata {
            KeysetTextItem::metadata()
        }
        fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
            &[]
        }
    }
    impl FromSqlRow<DefaultBackend> for PgEnumDomainItem {
        fn from_row(row: &<DefaultBackend as OrmBackend>::Row) -> graphql_orm::Result<Self> {
            use graphql_orm::sqlx::Row;
            let raw_stage = row.try_get_raw("stage")?;
            let stage = raw_stage
                .as_str()
                .map_err(|error| graphql_orm::sqlx::Error::ColumnDecode {
                    index: "stage".to_string(),
                    source: error,
                })?
                .to_owned();
            Ok(Self {
                id: row.try_get("id")?,
                _scope: row.try_get("scope")?,
                stage,
            })
        }
    }
    impl AuthorizedKeysetEntity for PgEnumDomainItem {
        const KEYSET_ORDER: &'static [KeysetOrderColumn] = &[
            KeysetOrderColumn::asc("stage").not_null(),
            KeysetOrderColumn::asc("id").not_null(),
        ];
        const KEYSET_FINGERPRINT: &'static str = "pg-custom-enum-domain";
        const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] = &[
            KeysetCursorField {
                column: "stage",
                api_name: "stage",
                read_policy: None,
                graphql_readable: true,
            },
            KeysetCursorField {
                column: "id",
                api_name: "id",
                read_policy: None,
                graphql_readable: true,
            },
        ];
        fn keyset_values(&self) -> Vec<KeysetValue> {
            vec![
                KeysetValue::String(self.stage.clone()),
                KeysetValue::String(self.id.clone()),
            ]
        }
    }
    execute(
        db,
        "CREATE TYPE keyset_stage_enum AS ENUM ('low', 'mid', 'high');
         CREATE DOMAIN keyset_text_dom AS TEXT;
         CREATE DOMAIN keyset_char_dom AS CHAR(8);",
    )
    .await;
    for (case_name, col_type, vals) in [
        (
            "pg enum",
            "keyset_stage_enum",
            "('1', 1, 'low'), ('2', 1, 'mid'), ('3', 1, 'high')",
        ),
        (
            "pg text domain",
            "keyset_text_dom",
            "('1', 1, 'alpha'), ('2', 1, 'beta'), ('3', 1, 'gamma')",
        ),
        (
            "pg char(8) domain",
            "keyset_char_dom",
            "('1', 1, 'l'), ('2', 1, 'l'), ('3', 1, 'm')",
        ),
    ] {
        let custom_pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&owned.owner.url)
            .await
            .unwrap();
        let custom_db = Database::new(custom_pool);
        execute(&custom_db, "DROP TABLE IF EXISTS keyset_pg_custom_items").await;
        execute(
            &custom_db,
            &format!(
                "CREATE TABLE keyset_pg_custom_items (
                     id TEXT NOT NULL PRIMARY KEY,
                     scope BIGINT NOT NULL,
                     stage {col_type} NOT NULL
                 );
                 INSERT INTO keyset_pg_custom_items (id, scope, stage) VALUES {vals};"
            ),
        )
        .await;
        for backward in [false, true] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<PgEnumDomainItem>::new()
                        .fetch_authorized_keyset_connection(&custom_db, None, None, input)
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_exact_once(
                out,
                &["1", "2", "3"],
                &format!("{case_name} backward={backward}"),
            );
        }
    }

    // B4. PostgreSQL date-filter String column on TEXT and CHAR(20).
    let date_filter = KeysetDateTextItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    for col_type in ["TEXT", "CHAR(24)"] {
        let dt_pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&owned.owner.url)
            .await
            .unwrap();
        let dt_db = Database::new(dt_pool);
        execute(&dt_db, "DROP TABLE IF EXISTS keyset_date_text_items").await;
        execute(
            &dt_db,
            &format!(
                "CREATE TABLE keyset_date_text_items (
                     id TEXT NOT NULL PRIMARY KEY,
                     scope BIGINT NOT NULL,
                     recorded_at {col_type} NOT NULL
                 );
                 INSERT INTO keyset_date_text_items (id, scope, recorded_at) VALUES
                     ('1', 1, '2026-01-01T00:00:00Z'),
                     ('2', 1, '2026-01-02T00:00:00Z'),
                     ('3', 1, '2026-01-03T00:00:00Z');"
            ),
        )
        .await;
        for backward in [false, true] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<KeysetDateTextItem>::new()
                        .filter(&date_filter)
                        .fetch_authorized_keyset_connection(&dt_db, None, None, input)
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_exact_once(
                out,
                &["1", "2", "3"],
                &format!("pg date-text {col_type} backward={backward}"),
            );
        }
    }

    // B5. Healthy REAL (FLOAT4) column on PostgreSQL must traverse every row once.
    execute(
        db,
        "CREATE TABLE keyset_typed_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             flag BOOLEAN NOT NULL,
             rank BIGINT NOT NULL,
             ratio32 REAL NOT NULL,
             ratio64 DOUBLE PRECISION NOT NULL
         );
         INSERT INTO keyset_typed_items (id, scope, flag, rank, ratio32, ratio64) VALUES
             ('a', 1, TRUE, 1, 0.1::real, 1.0),
             ('b', 1, TRUE, 2, 0.2::real, 2.0),
             ('c', 1, TRUE, 3, 0.3::real, 3.0);",
    )
    .await;
    let typed_filter = KeysetTypedItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let real_order = vec![
        KeysetOrderColumn::asc(typed_column("ratio32")),
        KeysetOrderColumn::asc(typed_column("id")),
    ];
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTypedItem>::new()
                    .filter(&typed_filter)
                    .fetch_authorized_keyset_connection_with_order(
                        db,
                        None,
                        None,
                        input,
                        Some(real_order.clone()),
                    )
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["a", "b", "c"],
            &format!("pg float4 backward={backward}"),
        );
    }

    // C. Non-finite FLOAT8 (NaN / Infinity) must fail clearly, never loop or silently drop.
    execute(
        db,
        "DELETE FROM keyset_typed_items;
         INSERT INTO keyset_typed_items (id, scope, flag, rank, ratio32, ratio64) VALUES
             ('a', 1, TRUE, 1, 1.0, 1.0),
             ('b', 1, TRUE, 2, 2.0, 'Infinity'::float8),
             ('c', 1, TRUE, 3, 3.0, 'NaN'::float8);",
    )
    .await;
    let ratio_order = vec![KeysetOrderColumn::asc(typed_column("ratio64"))];
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTypedItem>::new()
                    .filter(&typed_filter)
                    .fetch_authorized_keyset_connection_with_order(
                        db,
                        None,
                        None,
                        input,
                        Some(ratio_order.clone()),
                    )
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_failed(out, &format!("pg non-finite float8 backward={backward}"));
    }

    owned.finish();
}

#[cfg(feature = "_mssql")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn mssql_varchar_sql_collation_and_bool_int_never_end_early_or_loop() {
    let owned = Owned::start().await;
    let capture = Capture::default();
    let db = owned
        .db
        .clone()
        .with_read_query_observer(capture.clone())
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 1, 100));

    // A. Declared VARCHAR(40) with SQL_Latin1_General_CP1_CI_AS:
    // keyset cursor bounds convert parameters with CAST(@P1 AS VARCHAR(40)), so
    // ORDER BY and the cursor predicate agree under SQL_ collations, visit 'a-b',
    // 'aa', 'ab' exactly once forward and backward (pages, tx, scans), and seek.
    execute(
        &db,
        "CREATE TABLE keyset_declared_varchar_items (
             id VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL
         );
         CREATE INDEX keyset_declared_varchar_order ON keyset_declared_varchar_items (scope, label, id);
         INSERT INTO keyset_declared_varchar_items (id, scope, label) VALUES
             ('1', 1, 'a-b'),
             ('2', 1, 'aa'),
             ('3', 1, 'ab');",
    )
    .await;
    let declared_filter = DeclaredVarcharItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<DeclaredVarcharItem>::new()
                    .filter(&declared_filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3"],
            &format!("mssql declared varchar sql collation generated backward={backward}"),
        );

        let tx_out = traverse_connection(
            1,
            backward,
            async |input| {
                let f = declared_filter.clone();
                db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        tx.keyset_connection_page::<DeclaredVarcharItem>(f, input)
                            .await
                    })
                })
                .await
                .map_err(|e| format!("{e:?}"))
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            tx_out,
            &["1", "2", "3"],
            &format!("mssql declared varchar sql collation tx backward={backward}"),
        );
    }
    let scan_out =
        traverse_scan::<DeclaredVarcharItem, _>(&db, &declared_filter, 1, |row| row.id.clone())
            .await;
    assert_exact_once(
        scan_out,
        &["1", "2", "3"],
        "mssql declared varchar sql collation scan",
    );

    // A1b. Declared VARCHAR(40) must use an Index Seek on [keyset_declared_varchar_order].
    let bulk_values = (0..200)
        .map(|i| format!("('r{i:04}', 2, 'lbl-{i:04}')"))
        .collect::<Vec<_>>()
        .join(", ");
    execute(
        &db,
        &format!(
            "INSERT INTO keyset_declared_varchar_items (id, scope, label) VALUES {bulk_values}"
        ),
    )
    .await;
    let seek_filter = DeclaredVarcharItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(2),
            ..Default::default()
        }),
        ..Default::default()
    };
    let p1 = EntityQuery::<DeclaredVarcharItem>::new()
        .filter(&seek_filter)
        .fetch_authorized_keyset_connection(
            &db,
            None,
            None,
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    capture.0.lock().unwrap().clear();
    let p2 = EntityQuery::<DeclaredVarcharItem>::new()
        .filter(&seek_filter)
        .fetch_authorized_keyset_connection(
            &db,
            None,
            None,
            KeysetConnectionInput {
                first: Some(10),
                after: p1.page_info.end_cursor.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(p2.edges.len(), 10);
    assert!(p2.page_info.has_previous_page);
    let declared_sql = capture.0.lock().unwrap().remove(0);
    assert!(
        declared_sql.contains("CAST(@P"),
        "declared VARCHAR keyset bound must cast parameter: {declared_sql}"
    );
    let plan_rows = DefaultBackend::fetch_rows(
        db.pool(),
        "SELECT CAST(p.query_plan AS NVARCHAR(MAX)) AS plan_xml \
         FROM sys.dm_exec_query_stats s CROSS APPLY sys.dm_exec_sql_text(s.sql_handle) t \
         CROSS APPLY sys.dm_exec_query_plan(s.plan_handle) p \
         WHERE CHARINDEX(@P1, t.text) > 0 ORDER BY s.last_execution_time DESC",
        &[SqlValue::String(declared_sql)],
    )
    .await
    .unwrap();
    let xml = plan_rows[0].try_get::<String, _>("plan_xml").unwrap();
    assert!(
        xml.contains("PhysicalOp=\"Index Seek\"")
            && xml.contains("Index=\"[keyset_declared_varchar_order]\""),
        "declared VARCHAR(40) keyset read must seek on its index: {xml}"
    );
    assert!(
        !xml.contains("PhysicalOp=\"Sort\"") && !xml.contains("LogicalOp=\"TopN Sort\""),
        "declared VARCHAR(40) keyset read must not sort: {xml}"
    );

    // A2. Declared VARCHAR(40) code-page round-trip checks:
    // - representable non-ASCII ('café' in CP1252) succeeds and visits every row once;
    // - unrepresentable forged cursor ('a😀b') and overlong cursor (>40 ASCII) fail clearly;
    // - unrepresentable stored value (UTF-8 column on CP1252 DB) fails clearly.
    execute(
        &db,
        "INSERT INTO keyset_declared_varchar_items (id, scope, label) VALUES
             ('c1', 3, 'a-b'),
             ('c2', 3, 'aa'),
             ('c3', 3, 'café');",
    )
    .await;
    let cp1252_filter = DeclaredVarcharItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(3),
            ..Default::default()
        }),
        ..Default::default()
    };
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<DeclaredVarcharItem>::new()
                    .filter(&cp1252_filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["c1", "c2", "c3"],
            &format!("mssql declared varchar cp1252 non-ascii backward={backward}"),
        );
    }
    let valid_cursor = p1.page_info.end_cursor.as_deref().unwrap();
    let hex = valid_cursor.strip_prefix("gomk1.").unwrap();
    let raw_bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let payload: serde_json::Value = serde_json::from_slice(&raw_bytes).unwrap();
    let fp = payload["order"].as_str().unwrap();
    for bad_label in ["a😀b".to_string(), "x".repeat(45)] {
        let bad_cursor = encode_keyset_cursor(
            fp,
            vec![
                KeysetValue::String(bad_label.clone()),
                KeysetValue::String("r0000".into()),
            ],
        );
        let err = EntityQuery::<DeclaredVarcharItem>::new()
            .filter(&seek_filter)
            .fetch_authorized_keyset_connection(
                &db,
                None,
                None,
                KeysetConnectionInput {
                    first: Some(10),
                    after: Some(bad_cursor),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            err.message.contains("round-trip") || err.message.contains("cursor"),
            "expected clear refusal for unrepresentable VARCHAR cursor {bad_label:?}: {err:?}"
        );
    }

    // Stored value in a UTF-8 column that cannot round-trip through DB default CP1252 CAST:
    execute(&db, "DROP TABLE keyset_declared_varchar_items").await;
    execute(
        &db,
        "CREATE TABLE keyset_declared_varchar_items (
             id VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label VARCHAR(40) COLLATE Latin1_General_100_CI_AS_SC_UTF8 NOT NULL
         );
         INSERT INTO keyset_declared_varchar_items (id, scope, label) VALUES
             ('u1', 1, N'a😀b');",
    )
    .await;
    let utf8_err = EntityQuery::<DeclaredVarcharItem>::new()
        .filter(&declared_filter)
        .fetch_authorized_keyset_connection(
            &db,
            None,
            None,
            KeysetConnectionInput {
                first: Some(1),
                ..Default::default()
            },
        )
        .await;
    assert!(
        utf8_err.is_err(),
        "unrepresentable stored UTF-8 value must fail clearly when CAST to CP1252 VARCHAR"
    );

    // A3. Declared CHAR(8) with SQL_Latin1_General_CP1_CI_AS:
    execute(
        &db,
        "CREATE TABLE keyset_declared_char_items (
             id CHAR(8) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label CHAR(8) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL
         );
         INSERT INTO keyset_declared_char_items (id, scope, label) VALUES
             ('1', 1, 'a-b'),
             ('2', 1, 'aa'),
             ('3', 1, 'ab');",
    )
    .await;
    let char_filter = DeclaredCharItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<DeclaredCharItem>::new()
                    .filter(&char_filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3"],
            &format!("mssql declared char(8) sql collation backward={backward}"),
        );
    }

    // A4. Undeclared VARCHAR(40) with a Windows collation (Latin1_General_100_CI_AS)
    // must NOT be refused and must visit 'a-b', 'aa', 'ab' exactly once forward and backward.
    execute(
        &db,
        "CREATE TABLE keyset_text_items (
             id VARCHAR(40) COLLATE Latin1_General_100_CI_AS NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             label VARCHAR(40) COLLATE Latin1_General_100_CI_AS NOT NULL
         );
         INSERT INTO keyset_text_items (id, scope, label) VALUES
             ('1', 1, 'a-b'),
             ('2', 1, 'aa'),
             ('3', 1, 'ab');",
    )
    .await;
    let filter = KeysetTextItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTextItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["1", "2", "3"],
            &format!("mssql undeclared varchar windows collation generated backward={backward}"),
        );
        let tx_out = traverse_connection(
            1,
            backward,
            async |input| {
                let f = filter.clone();
                db.transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(
                        async move { tx.keyset_connection_page::<KeysetTextItem>(f, input).await },
                    )
                })
                .await
                .map_err(|e| format!("{e:?}"))
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            tx_out,
            &["1", "2", "3"],
            &format!("mssql undeclared varchar windows collation tx backward={backward}"),
        );
    }
    let scan_out = traverse_scan::<KeysetTextItem, _>(&db, &filter, 1, |row| row.id.clone()).await;
    assert_exact_once(
        scan_out,
        &["1", "2", "3"],
        "mssql undeclared varchar windows collation scan",
    );

    // B. Healthy NVARCHAR(40) and NCHAR(8) (both CI_AS and BIN2) must visit every row once.
    for col_def in [
        "NVARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS",
        "NCHAR(8) COLLATE SQL_Latin1_General_CP1_CI_AS",
        "NVARCHAR(40) COLLATE Latin1_General_100_BIN2",
        "NCHAR(8) COLLATE Latin1_General_100_BIN2",
    ] {
        execute(&db, "DROP TABLE keyset_text_items").await;
        execute(
            &db,
            &format!(
                "CREATE TABLE keyset_text_items (
                     id NVARCHAR(40) NOT NULL PRIMARY KEY,
                     scope BIGINT NOT NULL,
                     label {col_def} NOT NULL
                 );
                 INSERT INTO keyset_text_items (id, scope, label) VALUES
                     (N'1', 1, N'a-b'),
                     (N'2', 1, N'aa'),
                     (N'3', 1, N'ab'),
                     (N'4', 1, N'aa');"
            ),
        )
        .await;
        for backward in [false, true] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<KeysetTextItem>::new()
                        .filter(&filter)
                        .fetch_authorized_keyset_connection(&db, None, None, input)
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_exact_once(
                out,
                &["1", "2", "3", "4"],
                &format!("mssql healthy {col_def} backward={backward}"),
            );
        }
    }

    // C. Healthy REAL (FLOAT(24)) column on SQL Server must visit every row once;
    // INT holding 2/-1 decoded into bool must fail clearly.
    execute(
        &db,
        "CREATE TABLE keyset_typed_items (
             id NVARCHAR(40) NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             flag INT NOT NULL,
             rank BIGINT NOT NULL,
             ratio32 REAL NOT NULL,
             ratio64 FLOAT NOT NULL
         );
         INSERT INTO keyset_typed_items (id, scope, flag, rank, ratio32, ratio64) VALUES
             (N'a', 1, -1, 1, 0.1, 1.0),
             (N'b', 1,  2, 2, 0.2, 2.0),
             (N'c', 1,  1, 3, 0.3, 3.0);",
    )
    .await;
    let typed_filter = KeysetTypedItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let real_order = vec![
        KeysetOrderColumn::asc(typed_column("ratio32")),
        KeysetOrderColumn::asc(typed_column("id")),
    ];
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTypedItem>::new()
                    .filter(&typed_filter)
                    .fetch_authorized_keyset_connection_with_order(
                        &db,
                        None,
                        None,
                        input,
                        Some(real_order.clone()),
                    )
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["a", "b", "c"],
            &format!("mssql real backward={backward}"),
        );
    }
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetTypedItem>::new()
                    .filter(&typed_filter)
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_failed(out, &format!("mssql int-as-bool backward={backward}"));
    }

    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn decimal_keyset_traverses_every_row_once() {
    let owned = Owned::start().await;
    let db = &owned.db;
    let ddl = if cfg!(feature = "sqlite") {
        "CREATE TABLE keyset_decimal_tx_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope INTEGER NOT NULL,
             amount INTEGER NOT NULL
         );
         INSERT INTO keyset_decimal_tx_items (id, scope, amount) VALUES
             ('a', 1, -150), ('b', 1, 0), ('c', 1, 1250), ('d', 1, 1250);"
    } else if cfg!(feature = "postgres") {
        "CREATE TABLE keyset_decimal_tx_items (
             id TEXT NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             amount NUMERIC(18, 2) NOT NULL
         );
         INSERT INTO keyset_decimal_tx_items (id, scope, amount) VALUES
             ('a', 1, -1.50), ('b', 1, 0.00), ('c', 1, 12.50), ('d', 1, 12.50);"
    } else {
        "CREATE TABLE keyset_decimal_tx_items (
             id NVARCHAR(40) NOT NULL PRIMARY KEY,
             scope BIGINT NOT NULL,
             amount DECIMAL(18, 2) NOT NULL
         );
         INSERT INTO keyset_decimal_tx_items (id, scope, amount) VALUES
             (N'a', 1, -1.50), (N'b', 1, 0.00), (N'c', 1, 12.50), (N'd', 1, 12.50);"
    };
    execute(db, ddl).await;

    let filter = KeysetDecimalTxItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let amount_col = KeysetDecimalTxItem::KEYSET_FIELDS
        .iter()
        .find(|f| f.api_name == "amount")
        .unwrap()
        .column;
    let order = vec![KeysetOrderColumn::asc(amount_col)];
    for backward in [false, true] {
        let out = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<KeysetDecimalTxItem>::new()
                    .filter(&filter)
                    .fetch_authorized_keyset_connection_with_order(
                        db,
                        None,
                        None,
                        input,
                        Some(order.clone()),
                    )
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            out,
            &["a", "b", "c", "d"],
            &format!("decimal keyset backward={backward}"),
        );
    }

    // On SQLite, a TEXT value stored in a DECIMAL (scaled INTEGER) column must not loop.
    #[cfg(feature = "sqlite")]
    {
        execute(
            db,
            "DROP TABLE keyset_decimal_tx_items;
             CREATE TABLE keyset_decimal_tx_items (
                 id TEXT NOT NULL PRIMARY KEY,
                 scope INTEGER NOT NULL,
                 amount TEXT NOT NULL
             );
             INSERT INTO keyset_decimal_tx_items (id, scope, amount) VALUES
                 ('a', 1, '-150'), ('b', 1, '0'), ('c', 1, '1250'), ('d', 1, '1250');",
        )
        .await;
        for backward in [false, true] {
            let out = traverse_connection(
                1,
                backward,
                async |input| {
                    EntityQuery::<KeysetDecimalTxItem>::new()
                        .filter(&filter)
                        .fetch_authorized_keyset_connection_with_order(
                            db,
                            None,
                            None,
                            input,
                            Some(order.clone()),
                        )
                        .await
                        .map_err(|e| e.message)
                },
                |row| row.id.clone(),
            )
            .await;
            assert_failed(
                out,
                &format!("sqlite decimal text affinity backward={backward}"),
            );
        }
    }

    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn forged_cursor_never_reaches_hidden_rows() {
    struct ScopeOnePolicy;

    impl RowPolicy for ScopeOnePolicy {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a graphql_orm::async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<
            'a,
            graphql_orm::async_graphql::Result<ReadVisibility>,
        > {
            Box::pin(async {
                let filter = KeysetTextItemWhereInput {
                    scope: Some(IntFilter {
                        eq: Some(1),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                    DefaultBackend,
                    _,
                >(&filter)?))
            })
        }

        fn can_read_row<'a>(
            &'a self,
            _: Option<&'a graphql_orm::async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
        {
            Box::pin(async { Ok(true) })
        }

        fn can_write_row<'a>(
            &'a self,
            _: Option<&'a graphql_orm::async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
        {
            Box::pin(async { Ok(true) })
        }
    }

    let owned = Owned::start().await;
    let mut db = owned.db.clone();
    db.set_row_policy(ScopeOnePolicy);

    let text_ty = if cfg!(feature = "_mssql") {
        "NVARCHAR(40)"
    } else if cfg!(feature = "postgres") {
        "CHAR(8)"
    } else {
        "TEXT"
    };
    execute(
        &db,
        &format!(
            "CREATE TABLE keyset_text_items (
                 id {text_ty} NOT NULL PRIMARY KEY,
                 scope BIGINT NOT NULL,
                 label {text_ty} NOT NULL
             );
             INSERT INTO keyset_text_items (id, scope, label) VALUES
                 ('a', 1, 'visible1'),
                 ('b', 1, 'visible2'),
                 ('h', 2, 'hidden');"
        ),
    )
    .await;

    let first = EntityQuery::<KeysetTextItem>::new()
        .fetch_authorized_keyset_connection(
            &db,
            None,
            None,
            KeysetConnectionInput {
                first: Some(1),
                ..Default::default()
            },
        )
        .await;
    if let Ok(page) = first {
        let cursor = page.page_info.end_cursor.unwrap();
        let hex = cursor.strip_prefix("gomk1.").unwrap();
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let order_fp = envelope["order"].as_str().unwrap();
        // Verify original cursor decodes
        assert!(decode_keyset_cursor(&cursor, order_fp, 2).is_ok());

        // Forge cursor targeting hidden row's position with trailing spaces / wrong case
        for forged_values in [
            vec![
                KeysetValue::String("a".to_string()),
                KeysetValue::String("a".to_string()),
            ],
            vec![
                KeysetValue::String("hidden  ".to_string()),
                KeysetValue::String("a".to_string()),
            ],
            vec![
                KeysetValue::String("HIDDEN".to_string()),
                KeysetValue::String("0".to_string()),
            ],
        ] {
            let forged = encode_keyset_cursor(order_fp, forged_values);
            for input in [
                KeysetConnectionInput {
                    first: Some(10),
                    after: Some(forged.clone()),
                    ..Default::default()
                },
                KeysetConnectionInput {
                    last: Some(10),
                    before: Some(forged),
                    ..Default::default()
                },
            ] {
                if let Ok(conn) = EntityQuery::<KeysetTextItem>::new()
                    .fetch_authorized_keyset_connection(&db, None, None, input)
                    .await
                {
                    for edge in conn.edges {
                        assert_eq!(edge.node.scope, 1, "forged cursor leaked hidden row");
                    }
                }
            }
        }

        // A forged cursor must also never bypass a field read policy.
        struct DenyLabelPolicy;
        impl FieldPolicy for DenyLabelPolicy {
            fn can_read_field<'a>(
                &'a self,
                _: &'a graphql_orm::async_graphql::Context<'_>,
                _: &'a Database,
                _: &'static str,
                field: &'static str,
                _: Option<&'static str>,
                _: Option<&'a (dyn std::any::Any + Send + Sync)>,
            ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
            {
                Box::pin(async move { Ok(field != "label") })
            }
            fn can_write_field<'a>(
                &'a self,
                _: &'a graphql_orm::async_graphql::Context<'_>,
                _: &'a Database,
                _: &'static str,
                _: &'static str,
                _: Option<&'static str>,
                _: Option<&'a (dyn std::any::Any + Send + Sync)>,
                _: Option<&'a (dyn std::any::Any + Send + Sync)>,
            ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
            {
                Box::pin(async { Ok(false) })
            }
            fn can_read_repository_field<'a>(
                &'a self,
                _: Option<AccessContext<'a>>,
                _: &'a Database,
                _: &'static str,
                field: &'static str,
                _: Option<&'static str>,
                _: Option<&'a (dyn std::any::Any + Send + Sync)>,
            ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
            {
                Box::pin(async move { Ok(field != "label") })
            }
        }
        let mut denied_db = db.clone();
        denied_db.set_field_policy(DenyLabelPolicy);
        let forged_field = encode_keyset_cursor(
            order_fp,
            vec![
                KeysetValue::String("a".to_string()),
                KeysetValue::String("a".to_string()),
            ],
        );
        let err = EntityQuery::<KeysetTextItem>::new()
            .fetch_authorized_keyset_connection(
                &denied_db,
                None,
                None,
                KeysetConnectionInput {
                    first: Some(10),
                    after: Some(forged_field),
                    ..Default::default()
                },
            )
            .await
            .expect_err("forged cursor must be refused when order field policy denies read");
        assert!(
            format!("{err:?}").contains("FORBIDDEN")
                || err.message.to_ascii_lowercase().contains("forbidden"),
            "unexpected error for denied order field: {err:?}"
        );
    }

    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn healthy_keyset_reads_keep_using_their_index() {
    let owned = Owned::start().await;
    let capture = Capture::default();
    let db = owned.db.clone().with_read_query_observer(capture.clone());

    let text_ty = if cfg!(feature = "_mssql") {
        "NVARCHAR(40)"
    } else if cfg!(feature = "postgres") {
        "VARCHAR(40)"
    } else {
        "TEXT"
    };
    execute(
        &db,
        &format!(
            "CREATE TABLE keyset_text_items (
                 id {text_ty} NOT NULL PRIMARY KEY,
                 scope BIGINT NOT NULL,
                 label {text_ty} NOT NULL
             );
             CREATE INDEX keyset_text_items_order ON keyset_text_items (scope, label, id);"
        ),
    )
    .await;
    let values = (0..300)
        .map(|i| {
            let scope = if i < 250 { 1 } else { 2 };
            format!("('id_{i:04}', {scope}, 'label_{i:04}')")
        })
        .collect::<Vec<_>>()
        .join(", ");
    execute(
        &db,
        &format!("INSERT INTO keyset_text_items (id, scope, label) VALUES {values}"),
    )
    .await;
    #[cfg(feature = "postgres")]
    execute(&db, "ANALYZE keyset_text_items").await;

    let filter = KeysetTextItemWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let page1 = EntityQuery::<KeysetTextItem>::new()
        .filter(&filter)
        .fetch_authorized_keyset_connection(
            &db,
            None,
            None,
            KeysetConnectionInput {
                first: Some(100),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    capture.0.lock().unwrap().clear();
    let page2 = EntityQuery::<KeysetTextItem>::new()
        .filter(&filter)
        .fetch_authorized_keyset_connection(
            &db,
            None,
            None,
            KeysetConnectionInput {
                first: Some(10),
                after: page1.page_info.end_cursor,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page2.edges.len(), 10);
    assert!(page2.page_info.has_previous_page);
    let mut captured = capture.0.lock().unwrap().drain(..).collect::<Vec<_>>();
    let sql = captured.remove(0);
    let probe_sql = captured.remove(0);
    assert!(
        probe_sql.starts_with("SELECT 1 AS found FROM "),
        "expected opposite-side existence probe, got: {probe_sql}"
    );

    #[cfg(not(feature = "_mssql"))]
    let (label_val, id_val, first_p2_label, first_p2_id) = {
        let last = page1.edges.last().unwrap();
        let first_p2 = page2.edges.first().unwrap();
        (
            last.node.label.clone(),
            last.node.id.clone(),
            first_p2.node.label.clone(),
            first_p2.node.id.clone(),
        )
    };

    #[cfg(feature = "sqlite")]
    {
        use graphql_orm::sqlx::Row;
        let plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            &format!("EXPLAIN QUERY PLAN {sql}"),
            &[
                SqlValue::Int(1),
                SqlValue::String(label_val.clone()),
                SqlValue::String(label_val.clone()),
                SqlValue::String(label_val),
                SqlValue::String(id_val),
            ],
        )
        .await
        .unwrap();
        let detail = plan_rows
            .iter()
            .map(|r| r.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            detail.contains("INDEX keyset_text_items_order (scope=? AND label>?)")
                || detail.contains("INDEX keyset_text_items_order (scope=? AND label>=?)"),
            "SQLite must seek on index for healthy text keyset: {detail}"
        );
        assert!(
            !detail.contains("TEMP B-TREE"),
            "SQLite must not sort for healthy text keyset: {detail}"
        );
        let probe_plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            &format!("EXPLAIN QUERY PLAN {probe_sql}"),
            &[
                SqlValue::Int(1),
                SqlValue::String(first_p2_label.clone()),
                SqlValue::String(first_p2_label.clone()),
                SqlValue::String(first_p2_label),
                SqlValue::String(first_p2_id),
            ],
        )
        .await
        .unwrap();
        let probe_detail = probe_plan_rows
            .iter()
            .map(|r| r.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            probe_detail.contains("INDEX keyset_text_items_order"),
            "SQLite outward opposite-side probe must use index: {probe_detail}"
        );
        assert!(
            !probe_detail.contains("TEMP B-TREE"),
            "SQLite outward opposite-side probe must not sort: {probe_detail}"
        );

        // Also confirm healthy lowercase UUID keyset reads still use their index.
        execute(
            &db,
            "CREATE TABLE keyset_uuid_items (
                 id TEXT NOT NULL PRIMARY KEY,
                 scope INTEGER NOT NULL,
                 label TEXT NOT NULL
             );
             CREATE INDEX keyset_uuid_items_order ON keyset_uuid_items (scope, id);",
        )
        .await;
        let uuid_rows = (0..50u128)
            .map(|i| format!("('{:032x}', 1, 'v')", i + 1))
            .map(|s| {
                // Insert hyphens at 8-4-4-4-12
                let hex = &s[2..34];
                format!(
                    "('{}-{}-{}-{}-{}', 1, 'v')",
                    &hex[0..8],
                    &hex[8..12],
                    &hex[12..16],
                    &hex[16..20],
                    &hex[20..32]
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        execute(
            &db,
            &format!("INSERT INTO keyset_uuid_items (id, scope, label) VALUES {uuid_rows}"),
        )
        .await;
        let uuid_filter = KeysetUuidItemWhereInput {
            scope: Some(IntFilter {
                eq: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        };
        let u1 = EntityQuery::<KeysetUuidItem>::new()
            .filter(&uuid_filter)
            .fetch_authorized_keyset_connection(
                &db,
                None,
                None,
                KeysetConnectionInput {
                    first: Some(10),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        capture.0.lock().unwrap().clear();
        let u2 = EntityQuery::<KeysetUuidItem>::new()
            .filter(&uuid_filter)
            .fetch_authorized_keyset_connection(
                &db,
                None,
                None,
                KeysetConnectionInput {
                    first: Some(10),
                    after: u1.page_info.end_cursor,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(u2.edges.len(), 10);
        let uuid_sql = capture.0.lock().unwrap().remove(0);
        let uuid_plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            &format!("EXPLAIN QUERY PLAN {uuid_sql}"),
            &[
                SqlValue::Int(1),
                SqlValue::Uuid(u1.edges.last().unwrap().node.id),
            ],
        )
        .await
        .unwrap();
        let uuid_detail = uuid_plan_rows
            .iter()
            .map(|r| r.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            uuid_detail.contains("INDEX keyset_uuid_items_order (scope=? AND id>?)"),
            "SQLite must seek on index for healthy lowercase UUID keyset: {uuid_detail}"
        );
        assert!(
            !uuid_detail.contains("TEMP B-TREE"),
            "SQLite must not sort for healthy lowercase UUID keyset: {uuid_detail}"
        );
    }

    #[cfg(feature = "postgres")]
    {
        use graphql_orm::sqlx::Row;
        let binds = [
            SqlValue::Int(1),
            SqlValue::PgKeysetString(label_val.clone()),
            SqlValue::PgKeysetString(label_val.clone()),
            SqlValue::PgKeysetString(label_val),
            SqlValue::PgKeysetString(id_val),
        ];
        let plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) {sql}"),
            &binds,
        )
        .await
        .unwrap();
        let json: serde_json::Value = plan_rows[0].get(0);
        let text = json.to_string();
        assert!(
            text.contains("keyset_text_items_order"),
            "PostgreSQL must use index for healthy VARCHAR keyset: {text}"
        );
        assert!(
            !text.contains("\"Sort\""),
            "PostgreSQL must not sort for healthy VARCHAR keyset: {text}"
        );
        fn count_rows(node: &serde_json::Value, total: &mut i64) {
            if node["Relation Name"].is_string() {
                *total += (node["Actual Rows"].as_f64().unwrap()
                    + node["Rows Removed by Filter"].as_f64().unwrap_or(0.0))
                    as i64;
            }
            for child in node["Plans"].as_array().into_iter().flatten() {
                count_rows(child, total);
            }
        }
        let mut scanned = 0;
        count_rows(&json[0]["Plan"], &mut scanned);
        assert!(
            scanned <= 12,
            "PostgreSQL deep keyset page must seek and read only ~1 page, scanned {scanned}: {text}"
        );
        let probe_binds = [
            SqlValue::Int(1),
            SqlValue::PgKeysetString(first_p2_label.clone()),
            SqlValue::PgKeysetString(first_p2_label.clone()),
            SqlValue::PgKeysetString(first_p2_label),
            SqlValue::PgKeysetString(first_p2_id),
        ];
        let probe_plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            &format!(
                "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) {probe_sql}"
            ),
            &probe_binds,
        )
        .await
        .unwrap();
        let probe_json: serde_json::Value = probe_plan_rows[0].get(0);
        let probe_text = probe_json.to_string();
        assert!(
            probe_text.contains("keyset_text_items_order"),
            "PostgreSQL outward opposite-side probe must use index: {probe_text}"
        );
        assert!(
            !probe_text.contains("\"Sort\""),
            "PostgreSQL outward opposite-side probe must not sort: {probe_text}"
        );
        let mut probe_scanned = 0;
        count_rows(&probe_json[0]["Plan"], &mut probe_scanned);
        assert!(
            probe_scanned <= 2,
            "PostgreSQL outward opposite-side probe must seek adjacent row, scanned {probe_scanned}: {probe_text}"
        );
    }

    #[cfg(feature = "_mssql")]
    {
        let plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            "SELECT CAST(p.query_plan AS NVARCHAR(MAX)) AS plan_xml, s.last_logical_reads AS pages \
             FROM sys.dm_exec_query_stats s CROSS APPLY sys.dm_exec_sql_text(s.sql_handle) t \
             CROSS APPLY sys.dm_exec_query_plan(s.plan_handle) p \
             WHERE CHARINDEX(@P1, t.text) > 0 ORDER BY s.last_execution_time DESC",
            &[SqlValue::String(sql)],
        )
        .await
        .unwrap();
        let xml = plan_rows[0].try_get::<String, _>("plan_xml").unwrap();
        assert!(
            xml.contains("Index=\"[keyset_text_items_order]\""),
            "SQL Server must use index for healthy NVARCHAR keyset: {xml}"
        );
        assert!(
            !xml.contains("PhysicalOp=\"Sort\"") && !xml.contains("LogicalOp=\"TopN Sort\""),
            "SQL Server must not sort for healthy NVARCHAR keyset: {xml}"
        );
        let probe_plan_rows = DefaultBackend::fetch_rows(
            db.pool(),
            "SELECT CAST(p.query_plan AS NVARCHAR(MAX)) AS plan_xml \
             FROM sys.dm_exec_query_stats s CROSS APPLY sys.dm_exec_sql_text(s.sql_handle) t \
             CROSS APPLY sys.dm_exec_query_plan(s.plan_handle) p \
             WHERE CHARINDEX(@P1, t.text) > 0 ORDER BY s.last_execution_time DESC",
            &[SqlValue::String(probe_sql)],
        )
        .await
        .unwrap();
        let probe_xml = probe_plan_rows[0].try_get::<String, _>("plan_xml").unwrap();
        assert!(
            probe_xml.contains("Index=\"[keyset_text_items_order]\""),
            "SQL Server outward opposite-side probe must use index: {probe_xml}"
        );
        assert!(
            !probe_xml.contains("PhysicalOp=\"Sort\"")
                && !probe_xml.contains("LogicalOp=\"TopN Sort\""),
            "SQL Server outward opposite-side probe must not sort: {probe_xml}"
        );
    }

    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn aliased_and_colliding_computed_order_columns_traverse_cleanly() {
    #[derive(Clone, Debug)]
    struct AliasedProjectedItem {
        id: String,
        // Selected via an aliased projection whose value differs from `sort_key`.
        sort_key: String,
    }
    impl DatabaseEntity for AliasedProjectedItem {
        const TABLE_NAME: &'static str = "keyset_aliased_items";
        const PLURAL_NAME: &'static str = "KeysetAliasedItems";
        const PRIMARY_KEY: &'static str = "id";
        const DEFAULT_SORT: &'static str = "keyset_aliased_items.sort_key ASC, id ASC";
        fn column_names() -> &'static [&'static str] {
            &[
                "id",
                "UPPER(sort_key) AS sort_key",
                "sort_key AS actual_key",
            ]
        }
    }
    impl DatabaseSearchSchema for AliasedProjectedItem {}
    impl DatabaseSchema for AliasedProjectedItem {
        fn columns() -> &'static [ColumnDef] {
            &[]
        }
        fn indexes() -> &'static [IndexDef] {
            &[]
        }
        fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
            &[]
        }
    }
    impl EntityRelations for AliasedProjectedItem {
        fn relation_metadata() -> &'static [RelationMetadata] {
            &[]
        }
    }
    impl Entity for AliasedProjectedItem {
        fn entity_name() -> &'static str {
            "AliasedProjectedItem"
        }
        fn metadata() -> &'static EntityMetadata {
            KeysetTextItem::metadata()
        }
        fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
            &[]
        }
    }
    impl FromSqlRow<DefaultBackend> for AliasedProjectedItem {
        fn from_row(row: &<DefaultBackend as OrmBackend>::Row) -> graphql_orm::Result<Self> {
            #[cfg(not(feature = "_mssql"))]
            use graphql_orm::sqlx::Row;
            Ok(Self {
                id: row.try_get("id")?,
                sort_key: row.try_get("actual_key")?,
            })
        }
    }
    impl AuthorizedKeysetEntity for AliasedProjectedItem {
        const KEYSET_ORDER: &'static [KeysetOrderColumn] = &[
            KeysetOrderColumn::asc("keyset_aliased_items.sort_key").not_null(),
            KeysetOrderColumn::asc("id").not_null(),
        ];
        const KEYSET_FINGERPRINT: &'static str = "aliased-projected-item";
        const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] = &[
            KeysetCursorField {
                column: "keyset_aliased_items.sort_key",
                api_name: "sortKey",
                read_policy: None,
                graphql_readable: true,
            },
            KeysetCursorField {
                column: "id",
                api_name: "id",
                read_policy: None,
                graphql_readable: true,
            },
        ];
        fn keyset_values(&self) -> Vec<KeysetValue> {
            vec![
                KeysetValue::String(self.sort_key.clone()),
                KeysetValue::String(self.id.clone()),
            ]
        }
    }

    #[derive(Clone, Debug)]
    struct CollidingComputedItem {
        id: String,
        rank: i64,
    }
    impl DatabaseEntity for CollidingComputedItem {
        const TABLE_NAME: &'static str = "keyset_computed_items";
        const PLURAL_NAME: &'static str = "KeysetComputedItems";
        const PRIMARY_KEY: &'static str = "id";
        const DEFAULT_SORT: &'static str = "rank ASC, id ASC";
        fn column_names() -> &'static [&'static str] {
            &["id", "rank"]
        }
    }
    impl DatabaseSearchSchema for CollidingComputedItem {}
    impl DatabaseSchema for CollidingComputedItem {
        fn columns() -> &'static [ColumnDef] {
            &[]
        }
        fn indexes() -> &'static [IndexDef] {
            &[]
        }
        fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
            &[]
        }
    }
    impl EntityRelations for CollidingComputedItem {
        fn relation_metadata() -> &'static [RelationMetadata] {
            &[]
        }
    }
    impl Entity for CollidingComputedItem {
        fn entity_name() -> &'static str {
            "CollidingComputedItem"
        }
        fn metadata() -> &'static EntityMetadata {
            KeysetTextItem::metadata()
        }
        fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
            &[]
        }
    }
    impl FromSqlRow<DefaultBackend> for CollidingComputedItem {
        fn from_row(row: &<DefaultBackend as OrmBackend>::Row) -> graphql_orm::Result<Self> {
            #[cfg(not(feature = "_mssql"))]
            use graphql_orm::sqlx::Row;
            Ok(Self {
                id: row.try_get("id")?,
                rank: row.try_get("rank")?,
            })
        }
    }
    impl AuthorizedKeysetEntity for CollidingComputedItem {
        const KEYSET_ORDER: &'static [KeysetOrderColumn] = &[
            KeysetOrderColumn::asc("rank").not_null(),
            KeysetOrderColumn::asc("id").not_null(),
        ];
        const KEYSET_FINGERPRINT: &'static str = "colliding-computed-item";
        const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] = &[
            KeysetCursorField {
                column: "rank",
                api_name: "rank",
                read_policy: None,
                graphql_readable: true,
            },
            KeysetCursorField {
                column: "id",
                api_name: "id",
                read_policy: None,
                graphql_readable: true,
            },
        ];
        fn keyset_values(&self) -> Vec<KeysetValue> {
            vec![
                KeysetValue::Int(self.rank * 10),
                KeysetValue::String(self.id.clone()),
            ]
        }
        fn render_derived_keyset_column(
            _backend: DatabaseBackend,
            column: &str,
            _clock: Option<graphql_orm::graphql::orm::PolicyClock>,
        ) -> graphql_orm::async_graphql::Result<Option<(String, Vec<SqlValue>, bool)>> {
            if column == "rank" {
                Ok(Some(("(rank * 10)".to_string(), Vec::new(), false)))
            } else {
                Ok(None)
            }
        }
    }

    let owned = Owned::start().await;
    let db = &owned.db;
    let text = if cfg!(feature = "_mssql") {
        "NVARCHAR(40)"
    } else {
        "VARCHAR(40)"
    };
    execute(
        db,
        &format!(
            "CREATE TABLE keyset_aliased_items (
                 id {text} NOT NULL PRIMARY KEY,
                 sort_key {text} NOT NULL,
                 display_label {text} NOT NULL
             );
             INSERT INTO keyset_aliased_items (id, sort_key, display_label) VALUES
                 ('1', 'a', 'DIFFERENT-1'),
                 ('2', 'b', 'DIFFERENT-2'),
                 ('3', 'c', 'DIFFERENT-3');
             CREATE TABLE keyset_computed_items (
                 id {text} NOT NULL PRIMARY KEY,
                 rank BIGINT NOT NULL
             );
             INSERT INTO keyset_computed_items (id, rank) VALUES
                 ('1', 1),
                 ('2', 2),
                 ('3', 3);"
        ),
    )
    .await;

    for backward in [false, true] {
        let aliased = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<AliasedProjectedItem>::new()
                    .fetch_authorized_keyset_connection(db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            aliased,
            &["1", "2", "3"],
            &format!("aliased projected column backward={backward}"),
        );

        let computed = traverse_connection(
            1,
            backward,
            async |input| {
                EntityQuery::<CollidingComputedItem>::new()
                    .fetch_authorized_keyset_connection(db, None, None, input)
                    .await
                    .map_err(|e| e.message)
            },
            |row| row.id.clone(),
        )
        .await;
        assert_exact_once(
            computed,
            &["1", "2", "3"],
            &format!("colliding computed order column backward={backward}"),
        );
    }

    owned.finish();
}
