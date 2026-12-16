#![cfg(all(feature = "sqlite", feature = "_mssql"))]

use std::collections::BTreeSet;

use graphql_orm::async_graphql::{self, Object, Schema};
use graphql_orm::db::Database;
use graphql_orm::prelude::*;
use graphql_orm_router_protocol::{
    ArgumentDescriptor, AuthorizationRequirement, CapabilitySet, Fingerprint, OperationDescriptor,
    RootOperationType, SubgraphDescriptorBuilder, UnrepresentablePolicy, UnrepresentablePolicyCode,
};

// ---------------------------------------------------------------------------
// Fixture entities: MSSQL external_read_only + SQLite managed
// ---------------------------------------------------------------------------

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Accounts",
    plural = "Accounts",
    schema_policy = "external_read_only",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "accounts.read",
    federation_key
)]
pub struct Account {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub code: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.CatalogItems",
    plural = "CatalogItems",
    schema_policy = "external_read_only",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "catalog_items.read"
)]
pub struct CatalogItem {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub title: String,
}

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.SalesOrders",
    plural = "SalesOrders",
    schema_policy = "external_read_only",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "sales_orders.read"
)]
pub struct SalesOrder {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub account_id: String,
    #[graphql(skip)]
    #[relation(target = "Account", from = "account_id", to = "id")]
    pub account: Option<Account>,
}

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "option_groups",
    plural = "OptionGroups",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "option_groups.read"
)]
pub struct OptionGroup {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub label: String,
    #[graphql(skip)]
    #[relation(target = "OptionEntry", from = "id", to = "group_id", multiple)]
    pub entries: Vec<OptionEntry>,
}

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "option_entries",
    plural = "OptionEntries",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "option_entries.read"
)]
pub struct OptionEntry {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub group_id: String,
    #[filterable(type = "string")]
    pub value: String,
    #[graphql(skip)]
    #[relation(target = "OptionGroup", from = "group_id", to = "id")]
    pub group: Option<OptionGroup>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "cache_freshness",
    plural = "CacheFreshnesses",
    schema_policy = "managed",
    default_sort = "id ASC",
    auth = "required",
    read_policy = "cache_freshness.read",
    changed_started = true
)]
pub struct CacheFreshness {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "number")]
    pub generation: i64,
}

pub mod schema_primary {
    use super::*;

    graphql_orm::compose_schema_roots! {
        auth: "required",
        require_policies: true,
        max_page_limit: 200,
        client_metadata: true,
        federation: true,
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [Account, CatalogItem, SalesOrder],
            },
            cache: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [CacheFreshness],
                entities: [OptionGroup, OptionEntry, CacheFreshness],
            },
        },
    }
}

pub mod schema_reordered_and_relabeled {
    use super::*;

    graphql_orm::compose_schema_roots! {
        auth: "required",
        require_policies: true,
        max_page_limit: 200,
        client_metadata: true,
        federation: true,
        root_sets: {
            local_projection: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [CacheFreshness],
                entities: [CacheFreshness, OptionEntry, OptionGroup],
            },
            external_erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [SalesOrder, CatalogItem, Account],
            },
        },
    }
}

/// Extract top-level field names defined on `type <TypeName> { ... }` in SDL.
fn sdl_object_fields(sdl: &str, type_name: &str) -> BTreeSet<String> {
    let header = format!("type {type_name} {{");
    let Some(start) = sdl.find(&header) else {
        return BTreeSet::new();
    };
    let rest = &sdl[start + header.len()..];
    let end = rest.find("\n}").unwrap_or(rest.len());
    let body = &rest[..end];
    let mut fields = BTreeSet::new();
    let mut in_block_comment = false;
    let mut paren_depth: usize = 0;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("\"\"\"") {
            if rest.is_empty() || !rest.contains("\"\"\"") {
                in_block_comment = !in_block_comment;
            }
            continue;
        }
        if in_block_comment || line.starts_with('"') || line.starts_with('#') {
            continue;
        }
        if paren_depth == 0 {
            let name: String = line
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() && !name.starts_with('_') {
                fields.insert(name);
            }
        }
        for ch in line.chars() {
            match ch {
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    fields
}

#[test]
fn sdl_and_catalog_parity_for_mixed_mssql_readonly_and_sqlite_managed() {
    let schema: schema_primary::AppSchema = Schema::build(
        schema_primary::QueryRoot::default(),
        schema_primary::MutationRoot::default(),
        schema_primary::SubscriptionRoot::default(),
    )
    .enable_federation()
    .finish();
    let sdl = schema.sdl();

    // No Mutation type in SDL.
    assert!(
        !sdl.contains("type Mutation {"),
        "composed read-only + generated_mutations:\"none\" schema must not expose Mutation type:\n{sdl}"
    );

    let op_catalog = schema_primary::graphql_orm_operation_catalog();
    let exposed_queries: BTreeSet<String> = op_catalog
        .exposed_operations()
        .filter(|op| op.kind() == GraphqlOperationKind::Query)
        .map(|op| op.field_name().to_owned())
        .collect();
    let exposed_mutations: Vec<_> = op_catalog
        .exposed_operations()
        .filter(|op| op.kind() == GraphqlOperationKind::Mutation)
        .collect();
    let exposed_subscriptions: BTreeSet<String> = op_catalog
        .exposed_operations()
        .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
        .map(|op| op.field_name().to_owned())
        .collect();

    assert!(exposed_mutations.is_empty(), "no mutations may be exposed");

    let sdl_queries = sdl_object_fields(&sdl, "Query");
    assert_eq!(
        sdl_queries, exposed_queries,
        "SDL Query fields must match exposed operation catalog Query coordinates exactly"
    );

    let sdl_subscriptions = sdl_object_fields(&sdl, "Subscription");
    assert_eq!(
        sdl_subscriptions, exposed_subscriptions,
        "SDL Subscription fields must match exposed operation catalog Subscription coordinates"
    );
    assert_eq!(
        sdl_subscriptions.len(),
        1,
        "only CacheFreshness Changed subscription should be exposed: {sdl_subscriptions:?}"
    );
    assert!(
        sdl_subscriptions.contains(CacheFreshness::__GOM_CHANGED_ROOT_NAME),
        "expected {} in {sdl_subscriptions:?}",
        CacheFreshness::__GOM_CHANGED_ROOT_NAME
    );

    // Semantic catalog parity & max_page_limit binding.
    let semantic = schema_primary::graphql_orm_semantic_catalog();
    semantic.validate().expect("semantic catalog validates");
    let semantic_entities: BTreeSet<&str> = semantic
        .entities
        .iter()
        .map(|e| e.entity_name.as_str())
        .collect();
    assert_eq!(
        semantic_entities,
        BTreeSet::from([
            "Account",
            "CacheFreshness",
            "CatalogItem",
            "OptionEntry",
            "OptionGroup",
            "SalesOrder",
        ])
    );
    let group_semantic = semantic
        .entities
        .iter()
        .find(|e| e.entity_name == "OptionGroup")
        .expect("OptionGroup in semantic catalog");
    let entries_field = group_semantic
        .fields
        .iter()
        .find(|f| f.field_name == "entries")
        .expect("entries relation on OptionGroup");
    match &entries_field.type_ref {
        GraphqlSemanticTypeRef::List { maximum_items, .. } => {
            assert_eq!(*maximum_items, Some(200), "declared max_page_limit applied");
        }
        other => panic!("expected list type ref for OptionGroup.entries, got {other:?}"),
    }

    // Resolver catalog lists mounted relations on both backends and Federation key on Account.
    let resolvers =
        schema_primary::graphql_orm_resolver_catalog().expect("resolver catalog validates");
    assert!(
        resolvers
            .relations
            .iter()
            .any(|r| r.type_name == "SalesOrder"
                && r.field_name == "account"
                && r.target == "Account"),
        "expected SalesOrder.account in resolver catalog: {:?}",
        resolvers.relations
    );
    assert!(
        resolvers
            .relations
            .iter()
            .any(|r| r.type_name == "OptionEntry"
                && r.field_name == "group"
                && r.target == "OptionGroup"),
        "expected OptionEntry.group in resolver catalog: {:?}",
        resolvers.relations
    );
    assert!(
        resolvers.entities.iter().any(|e| e.type_name == "Account"),
        "expected Federation entity resolver for Account: {:?}",
        resolvers.entities
    );

    // Client metadata includes CacheFreshness Changed stream and relationships from both sets.
    let client_meta = schema_primary::graphql_orm_client_metadata();
    client_meta
        .validate_against(semantic)
        .expect("client metadata validates against semantic catalog");
    let freshness_meta = client_meta
        .entities
        .iter()
        .find(|e| e.entity_name == "CacheFreshness")
        .expect("CacheFreshness in client metadata");
    assert!(freshness_meta.changed_stream.is_some());
    assert!(
        client_meta
            .entities
            .iter()
            .all(|e| e.entity_name == "CacheFreshness" || e.changed_stream.is_none()),
        "only CacheFreshness should publish a Changed stream in client metadata"
    );

    // Root-set descriptors & per-set module isolation.
    assert_eq!(schema_primary::GRAPHQL_ORM_ROOT_SETS.len(), 2);
    assert_eq!(
        &schema_primary::GRAPHQL_ORM_ROOT_SETS[0],
        schema_primary::erp::RootSet::DESCRIPTOR
    );
    assert_eq!(schema_primary::erp::RootSet::LABEL, "erp");
    assert_eq!(
        schema_primary::erp::RootSet::SCHEMA_POLICY,
        SchemaPolicy::ExternalReadOnly
    );
    assert_eq!(schema_primary::cache::RootSet::LABEL, "cache");
    assert_eq!(
        schema_primary::cache::RootSet::SCHEMA_POLICY,
        SchemaPolicy::Managed
    );
    assert!(
        schema_primary::erp::RootSet::DESCRIPTOR
            .entities
            .iter()
            .all(|e| !e.mutations_exposed && !e.subscriptions_exposed)
    );
    assert!(
        schema_primary::cache::RootSet::DESCRIPTOR
            .entities
            .iter()
            .all(|e| !e.mutations_exposed
                && (e.subscriptions_exposed == (e.entity_name == "CacheFreshness")))
    );

    // Per-set snapshots / targets keep MSSQL and SQLite completely separate.
    let erp_snap = schema_primary::erp::graphql_orm_schema_snapshot("v1");
    assert_eq!(erp_snap.entities.len(), 3);
    let cache_target = schema_primary::cache::graphql_orm_schema_target();
    let cache_backup = schema_primary::cache::graphql_orm_backup_entities();
    assert_eq!(cache_backup.len(), 3);
    assert!(cache_backup.iter().all(|e| !e.table_name.contains("dbo.")));
    assert_eq!(cache_target.schema.tables.len(), 3);
}

#[test]
fn fingerprints_are_independent_of_root_set_order_and_labels() {
    let op_a = schema_primary::graphql_orm_operation_catalog();
    let op_b = schema_reordered_and_relabeled::graphql_orm_operation_catalog();
    assert_eq!(op_a.fingerprint(), op_b.fingerprint());
    assert_eq!(
        op_a.authorization_fingerprint(),
        op_b.authorization_fingerprint()
    );
    assert_eq!(
        op_a.router_export_fingerprint(),
        op_b.router_export_fingerprint()
    );

    let sem_a = schema_primary::graphql_orm_semantic_catalog();
    let sem_b = schema_reordered_and_relabeled::graphql_orm_semantic_catalog();
    assert_eq!(sem_a.fingerprint, sem_b.fingerprint);

    let res_a = schema_primary::graphql_orm_resolver_catalog().expect("resolver catalog A");
    let res_b =
        schema_reordered_and_relabeled::graphql_orm_resolver_catalog().expect("resolver catalog B");
    assert_eq!(res_a.fingerprint, res_b.fingerprint);

    let cli_a = schema_primary::graphql_orm_client_metadata();
    let cli_b = schema_reordered_and_relabeled::graphql_orm_client_metadata();
    assert_eq!(cli_a.fingerprint, cli_b.fingerprint);

    assert_eq!(
        schema_primary::graphql_orm_interpretation_fingerprint(None),
        schema_reordered_and_relabeled::graphql_orm_interpretation_fingerprint(None)
    );
    assert_eq!(
        schema_primary::graphql_orm_interpretation_fingerprint(Some("key-v1")),
        schema_reordered_and_relabeled::graphql_orm_interpretation_fingerprint(Some("key-v1"))
    );

    // Labels are descriptive only and differ between the two modules.
    assert_eq!(schema_primary::GRAPHQL_ORM_ROOT_SETS[0].label, "erp");
    assert_eq!(
        schema_reordered_and_relabeled::GRAPHQL_ORM_ROOT_SETS[0].label,
        "local_projection"
    );
}

#[test]
fn router_subgraph_descriptor_builder_validates_composed_schema() {
    let schema: schema_primary::AppSchema = Schema::build(
        schema_primary::QueryRoot::default(),
        schema_primary::MutationRoot::default(),
        schema_primary::SubscriptionRoot::default(),
    )
    .enable_federation()
    .finish();
    let sdl = schema.sdl();

    let mut builder = SubgraphDescriptorBuilder::new(
        "composed-service",
        "composed",
        "https://composed.example/graphql",
        "https://composed.example/schema.graphql",
        Fingerprint::sha256(&sdl),
    )
    .expect("valid builder inputs")
    .capabilities(CapabilitySet {
        authorization_metadata: true,
        schema_fingerprints: true,
        ..CapabilitySet::default()
    })
    .require_semantic("authorizationMetadata");

    for op in schema_primary::graphql_orm_operation_catalog().exposed_operations() {
        let root_type = match op.kind() {
            GraphqlOperationKind::Query => RootOperationType::Query,
            GraphqlOperationKind::Mutation => RootOperationType::Mutation,
            GraphqlOperationKind::Subscription => RootOperationType::Subscription,
            _ => unreachable!("unexpected operation kind"),
        };
        builder = builder.operation(OperationDescriptor {
            root_type,
            field_name: op.field_name().to_owned(),
            arguments: op
                .arguments()
                .iter()
                .map(|arg| ArgumentDescriptor {
                    name: arg.graphql_name().to_owned(),
                    graphql_type: arg.graphql_type().to_owned(),
                    required: arg.graphql_type().trim_end().ends_with('!'),
                })
                .collect(),
            authorization: AuthorizationRequirement::SubgraphOnly {
                policy: UnrepresentablePolicy {
                    code: UnrepresentablePolicyCode::Custom,
                    detail: "subgraph enforces authoritative row and field policy".to_owned(),
                },
            },
        });
    }
    let descriptor = builder
        .build()
        .expect("composed subgraph descriptor validates");
    assert!(descriptor.operations.len() > 6);
    assert!(
        descriptor
            .operations
            .iter()
            .all(|op| op.root_type != RootOperationType::Mutation)
    );
    assert_eq!(
        descriptor
            .operations
            .iter()
            .filter(|op| op.root_type == RootOperationType::Subscription)
            .count(),
        1
    );
}

#[tokio::test]
async fn build_time_database_admission_and_missing_context_fail_closed() {
    let mssql_ado = "Server=tcp:127.0.0.1,1433;Database=erp;User Id=ro;Password=x;Encrypt=true;";
    let mssql_ro_pool = graphql_orm::db::mssql::MssqlPool::connect_ado(mssql_ado)
        .await
        .expect("lazy read-only mssql pool");
    let mssql_rw_pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(mssql_ado)
        .await
        .expect("lazy writable mssql pool");
    let mssql_ro = Database::<MssqlBackend>::builder(mssql_ro_pool)
        .max_page_limit(Some(200))
        .build();
    let mssql_rw = Database::<MssqlBackend>::builder(mssql_rw_pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .max_page_limit(Some(200))
        .build();

    struct AllowAllEntityPolicy;
    impl graphql_orm::graphql::orm::EntityPolicy<SqliteBackend> for AllowAllEntityPolicy {
        fn can_access_entity<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessKind,
            _: EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    struct AllowAllRowPolicy;
    impl graphql_orm::graphql::orm::RowPolicy<SqliteBackend> for AllowAllRowPolicy {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>>
        {
            Box::pin(async { Ok(ReadVisibility::Unrestricted) })
        }

        fn can_read_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }

        fn can_write_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    let sqlite_pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("in-memory sqlite pool");
    let mut sqlite_managed =
        Database::<SqliteBackend>::with_row_policy(sqlite_pool.clone(), AllowAllRowPolicy)
            .with_schema_policy(SchemaPolicy::Managed)
            .with_pagination_config(PaginationConfig {
                max_limit: Some(200),
                ..PaginationConfig::default()
            });
    sqlite_managed.set_entity_policy(AllowAllEntityPolicy);

    // 1. Valid handles build cleanly, expose no Mutation root, and execute SQLite queries.
    let built = schema_primary::try_schema_builder(schema_primary::RootSetDatabases {
        erp: mssql_ro.clone(),
        cache: sqlite_managed.clone(),
    })
    .expect("valid handles build composed schema");
    let schema: schema_primary::AppSchema = built.finish();
    assert!(
        !schema.sdl().contains("type Mutation {"),
        "schema built by try_schema_builder must not expose Mutation type"
    );
    let introspect = schema
        .execute(async_graphql::Request::new(
            "{ __schema { mutationType { name } } }",
        ))
        .await;
    assert!(introspect.errors.is_empty(), "{:?}", introspect.errors);
    assert_eq!(
        introspect.data.into_json().expect("introspection json"),
        serde_json::json!({ "__schema": { "mutationType": null } })
    );

    // Create the SQLite table for CacheFreshness and verify query execution works.
    graphql_orm::sqlx::query(
        "CREATE TABLE cache_freshness (id TEXT PRIMARY KEY NOT NULL, generation INTEGER NOT NULL)",
    )
    .execute(&sqlite_pool)
    .await
    .expect("create sqlite table");
    graphql_orm::sqlx::query("INSERT INTO cache_freshness (id, generation) VALUES ('g1', 7)")
        .execute(&sqlite_pool)
        .await
        .expect("insert seed row");

    let req =
        async_graphql::Request::new("{ cacheFreshnesses { edges { node { id generation } } } }")
            .data(AuthSubject::new("test-user"));
    let resp = schema.execute(req).await;
    assert!(
        resp.errors.is_empty(),
        "expected no errors, got {:?}",
        resp.errors
    );
    assert!(resp.data.to_string().contains("g1"));

    // 2. Writable MSSQL handle refused for external_read_only erp set.
    let err = schema_primary::try_schema_builder(schema_primary::RootSetDatabases {
        erp: mssql_rw,
        cache: sqlite_managed.clone(),
    })
    .err()
    .expect("expected DatabasePolicyMismatch");
    assert_eq!(
        err,
        RootSetCompositionError::DatabasePolicyMismatch {
            set: "erp",
            expected: SchemaPolicy::ExternalReadOnly,
            actual: SchemaPolicy::ExternalWritable,
        }
    );

    // 3. ExternalReadOnly SQLite handle refused for managed cache set.
    let sqlite_ro = Database::<SqliteBackend>::builder(sqlite_pool.clone())
        .schema_policy(SchemaPolicy::ExternalReadOnly)
        .max_page_limit(Some(200))
        .build();
    let err = schema_primary::try_schema_builder(schema_primary::RootSetDatabases {
        erp: mssql_ro.clone(),
        cache: sqlite_ro,
    })
    .err()
    .expect("expected DatabasePolicyMismatch");
    assert_eq!(
        err,
        RootSetCompositionError::DatabasePolicyMismatch {
            set: "cache",
            expected: SchemaPolicy::Managed,
            actual: SchemaPolicy::ExternalReadOnly,
        }
    );

    // 4. PageMaximumMismatch returned cleanly as Err (never panics).
    let sqlite_wrong_page = Database::<SqliteBackend>::builder(sqlite_pool.clone())
        .schema_policy(SchemaPolicy::Managed)
        .max_page_limit(Some(100))
        .build();
    let err = schema_primary::try_schema_builder(schema_primary::RootSetDatabases {
        erp: mssql_ro.clone(),
        cache: sqlite_wrong_page,
    })
    .err()
    .expect("expected PageMaximumMismatch");
    assert_eq!(
        err,
        RootSetCompositionError::PageMaximumMismatch {
            set: "cache",
            declared: 200,
            configured: Some(100),
        }
    );

    // 5. UncodedCallbackPolicyMismatch when handles disagree.
    let sqlite_uncoded = Database::<SqliteBackend>::builder(sqlite_pool)
        .schema_policy(SchemaPolicy::Managed)
        .max_page_limit(Some(200))
        .expose_uncoded_callback_messages(true)
        .build();
    let err = schema_primary::try_schema_builder(schema_primary::RootSetDatabases {
        erp: mssql_ro,
        cache: sqlite_uncoded,
    })
    .err()
    .expect("expected UncodedCallbackPolicyMismatch");
    assert_eq!(
        err,
        RootSetCompositionError::UncodedCallbackPolicyMismatch {
            first_set: "erp",
            first_enabled: false,
            second_set: "cache",
            second_enabled: true,
        }
    );

    // 6. Hand-built schema missing Database<SqliteBackend> fails closed.
    let hand_built: schema_primary::AppSchema = Schema::build(
        schema_primary::QueryRoot::default(),
        schema_primary::MutationRoot::default(),
        schema_primary::SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .finish();
    let resp = hand_built
        .execute(
            async_graphql::Request::new("{ cacheFreshnesses { edges { node { id } } } }")
                .data(AuthSubject::new("test-user")),
        )
        .await;
    assert!(
        !resp.errors.is_empty(),
        "missing database context must return a GraphQL error"
    );
    assert_eq!(resp.data, async_graphql::Value::Null);
    assert_eq!(resp.errors[0].message, "internal error");
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String("INTERNAL_ERROR".to_owned()))
    );
}

// ---------------------------------------------------------------------------
// Build-time DuplicateGraphqlTypeName test
// ---------------------------------------------------------------------------

mod duplicate_typename_fixture {
    mod erp_types {
        use graphql_orm::prelude::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            backend = "mssql",
            table = "dbo.ErpDupeItems",
            plural = "ErpDupeItems",
            schema_policy = "external_read_only",
            query_shapes = "list",
            default_sort = "id ASC"
        )]
        pub struct SharedItem {
            #[primary_key]
            #[sortable]
            pub id: String,
        }
    }

    mod cache_types {
        use graphql_orm::prelude::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            backend = "sqlite",
            table = "local_dupe_items",
            plural = "LocalDupeItems",
            schema_policy = "managed",
            query_shapes = "list",
            default_sort = "id ASC"
        )]
        pub struct SharedItem {
            #[primary_key]
            #[sortable]
            pub id: String,
        }
    }

    use cache_types::{SharedItem as LocalDupeItem, SharedItemQueries as LocalDupeItemQueries};
    use erp_types::{SharedItem as ErpDupeItem, SharedItemQueries as ErpDupeItemQueries};

    graphql_orm::compose_schema_roots! {
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [ErpDupeItem],
            },
            cache: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [LocalDupeItem],
            },
        },
    }
}

#[tokio::test]
async fn build_time_duplicate_graphql_type_name_returns_error() {
    let mssql_db = Database::<MssqlBackend>::connect_ado(
        "Server=tcp:127.0.0.1,1433;Database=erp;User Id=ro;Password=x;Encrypt=true;",
    )
    .await
    .expect("lazy mssql db");
    let sqlite_pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("sqlite pool");

    let err = duplicate_typename_fixture::try_schema_builder(
        duplicate_typename_fixture::RootSetDatabases {
            erp: mssql_db,
            cache: Database::<SqliteBackend>::new(sqlite_pool),
        },
    )
    .err()
    .expect("expected DuplicateGraphqlTypeName");
    match err {
        RootSetCompositionError::DuplicateGraphqlTypeName {
            graphql_type_name, ..
        } => {
            assert_eq!(graphql_type_name, "SharedItem");
        }
        other => panic!("expected DuplicateGraphqlTypeName, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Build-time CrossRootSetRelation (unmounted target) & UndeclaredHandwrittenRootFields
// ---------------------------------------------------------------------------

mod unmounted_relation_fixture {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "dbo.ExternalRefs",
        plural = "ExternalRefs",
        schema_policy = "external_read_only",
        default_sort = "id ASC"
    )]
    pub struct ExternalRef {
        #[primary_key]
        #[sortable]
        pub id: String,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "unmounted_targets",
        plural = "UnmountedTargets",
        schema_policy = "managed",
        default_sort = "id ASC"
    )]
    pub struct UnmountedTarget {
        #[primary_key]
        #[sortable]
        pub id: String,
    }

    #[derive(
        graphql_orm::async_graphql::SimpleObject,
        GraphQLEntity,
        GraphQLRelations,
        GraphQLOperations,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        backend = "sqlite",
        table = "local_owners",
        plural = "LocalOwners",
        schema_policy = "managed",
        default_sort = "id ASC"
    )]
    pub struct LocalOwner {
        #[primary_key]
        #[sortable]
        pub id: String,
        pub target_id: String,
        #[graphql(skip)]
        #[relation(target = "UnmountedTarget", from = "target_id", to = "id")]
        pub target: Option<UnmountedTarget>,
    }

    graphql_orm::compose_schema_roots! {
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [ExternalRef],
            },
            cache: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [LocalOwner],
            },
        },
    }
}

#[tokio::test]
async fn build_time_cross_root_set_relation_returns_error() {
    let mssql_db = Database::<MssqlBackend>::connect_ado(
        "Server=tcp:127.0.0.1,1433;Database=erp;User Id=ro;Password=x;Encrypt=true;",
    )
    .await
    .expect("lazy mssql db");
    let sqlite_pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("sqlite pool");

    let err = unmounted_relation_fixture::try_schema_builder(
        unmounted_relation_fixture::RootSetDatabases {
            erp: mssql_db,
            cache: Database::<SqliteBackend>::new(sqlite_pool),
        },
    )
    .err()
    .expect("expected CrossRootSetRelation");
    assert_eq!(
        err,
        RootSetCompositionError::CrossRootSetRelation {
            owner_set: "cache",
            owner_entity: "LocalOwner".to_owned(),
            field_name: "target",
            target_entity: "UnmountedTarget".to_owned(),
            target_set: None,
        }
    );
}

mod undeclared_handwritten_fixture {
    use super::*;

    #[derive(Default)]
    pub struct IncompleteHandwrittenQuery;

    #[Object]
    impl IncompleteHandwrittenQuery {
        async fn declared_ping(&self) -> bool {
            true
        }

        async fn secret_pong(&self) -> bool {
            true
        }
    }

    impl GraphqlRootFieldNames for IncompleteHandwrittenQuery {
        const ROOT_FIELD_NAMES: &'static [&'static str] = &["declaredPing"];
    }

    graphql_orm::compose_schema_roots! {
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [Account],
            },
            cache: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "none",
                extra_query_types: [IncompleteHandwrittenQuery],
                entities: [CacheFreshness],
            },
        },
    }
}

#[tokio::test]
async fn build_time_undeclared_handwritten_root_fields_returns_error() {
    let mssql_db = Database::<MssqlBackend>::connect_ado(
        "Server=tcp:127.0.0.1,1433;Database=erp;User Id=ro;Password=x;Encrypt=true;",
    )
    .await
    .expect("lazy mssql db");
    let sqlite_pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("sqlite pool");

    let err = undeclared_handwritten_fixture::try_schema_builder(
        undeclared_handwritten_fixture::RootSetDatabases {
            erp: mssql_db,
            cache: Database::<SqliteBackend>::new(sqlite_pool),
        },
    )
    .err()
    .expect("expected UndeclaredHandwrittenRootFields");
    assert_eq!(
        err,
        RootSetCompositionError::UndeclaredHandwrittenRootFields {
            owner: "IncompleteHandwrittenQuery",
            undeclared_fields: vec!["secretPong".to_owned()],
        }
    );
}

// ---------------------------------------------------------------------------
// Same-backend multi-source: SQL Server read-only + writable sets (#1616)
// ---------------------------------------------------------------------------

mod same_backend_mssql_fixture {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "dbo.StockLevels",
        plural = "StockLevels",
        schema_policy = "external_read_only",
        default_sort = "id ASC"
    )]
    pub struct StockLevel {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        pub quantity: i64,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "dbo.StockAdjustments",
        plural = "StockAdjustments",
        schema_policy = "external_writable",
        default_sort = "id ASC"
    )]
    pub struct StockAdjustment {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        pub delta: i64,
    }

    /// Reports which handle each lookup reaches.
    #[derive(Default)]
    pub struct HandleProbe;

    #[Object]
    impl HandleProbe {
        async fn level_source(
            &self,
            ctx: &async_graphql::Context<'_>,
        ) -> async_graphql::Result<String> {
            let db = graphql_orm::db::request_entity_database::<StockLevel, MssqlBackend>(ctx)?;
            Ok(db.source_label().unwrap_or_default().to_owned())
        }

        async fn adjustment_source(
            &self,
            ctx: &async_graphql::Context<'_>,
        ) -> async_graphql::Result<String> {
            let db =
                graphql_orm::db::request_entity_database::<StockAdjustment, MssqlBackend>(ctx)?;
            Ok(db.source_label().unwrap_or_default().to_owned())
        }

        async fn read_set_source(
            &self,
            ctx: &async_graphql::Context<'_>,
        ) -> async_graphql::Result<String> {
            let db = request_root_set_database::<erp_read::RootSet>(ctx)?;
            Ok(db.source_label().unwrap_or_default().to_owned())
        }

        async fn write_set_source(
            &self,
            ctx: &async_graphql::Context<'_>,
        ) -> async_graphql::Result<String> {
            let db = request_root_set_database::<erp_write::RootSet>(ctx)?;
            Ok(db.source_label().unwrap_or_default().to_owned())
        }

        async fn backend_typed_lookup(&self, ctx: &async_graphql::Context<'_>) -> bool {
            graphql_orm::db::request_database::<MssqlBackend>(ctx).is_ok()
        }
    }

    impl GraphqlRootFieldNames for HandleProbe {
        const ROOT_FIELD_NAMES: &'static [&'static str] = &[
            "levelSource",
            "adjustmentSource",
            "readSetSource",
            "writeSetSource",
            "backendTypedLookup",
        ];
    }

    graphql_orm::compose_schema_roots! {
        root_sets: {
            erp_read: {
                backend: "mssql",
                source_label: "erp_read",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                extra_query_types: [HandleProbe],
                entities: [StockLevel],
            },
            erp_write: {
                backend: "mssql",
                source_label: "erp_write",
                schema_policy: "external_writable",
                generated_mutations: "all",
                generated_subscriptions: "none",
                entities: [StockAdjustment],
            },
        },
    }
}

const SAME_BACKEND_ADO: &str =
    "Server=tcp:127.0.0.1,1433;Database=erp;User Id=svc;Password=x;Encrypt=true;";

async fn mssql_read_only_handle() -> Database<MssqlBackend> {
    Database::<MssqlBackend>::builder(
        graphql_orm::db::mssql::MssqlPool::connect_ado(SAME_BACKEND_ADO)
            .await
            .expect("lazy read-only pool"),
    )
    .schema_policy(SchemaPolicy::ExternalReadOnly)
    .build()
}

async fn mssql_writable_handle() -> Database<MssqlBackend> {
    Database::<MssqlBackend>::builder(
        graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(SAME_BACKEND_ADO)
            .await
            .expect("lazy writable pool"),
    )
    .schema_policy(SchemaPolicy::ExternalWritable)
    .build()
}

#[tokio::test]
async fn same_backend_mssql_read_only_and_writable_sets_serve_one_schema() {
    use same_backend_mssql_fixture as fixture;

    let read = mssql_read_only_handle().await.with_source_label("erp_read");
    let write = mssql_writable_handle().await.with_source_label("erp_write");
    let schema: fixture::AppSchema = fixture::try_schema_builder(fixture::RootSetDatabases {
        erp_read: read.clone(),
        erp_write: write.clone(),
    })
    .expect("labelled handles with matching access modes admit")
    // A writable handle appended by backend type is never reached.
    .data(write.clone())
    .finish();

    let sdl = schema.sdl();
    assert!(sdl.contains("createStockAdjustment"), "{sdl}");
    assert!(!sdl.contains("createStockLevel"), "{sdl}");
    let response = schema
        .execute(async_graphql::Request::new(
            "{ levelSource adjustmentSource readSetSource writeSetSource backendTypedLookup }",
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().expect("json"),
        serde_json::json!({
            "levelSource": "erp_read",
            "adjustmentSource": "erp_write",
            "readSetSource": "erp_read",
            "writeSetSource": "erp_write",
            "backendTypedLookup": false,
        })
    );
    assert_eq!(
        fixture::GRAPHQL_ORM_ROOT_SETS[0].source_label,
        Some("erp_read")
    );
    assert_eq!(
        fixture::GRAPHQL_ORM_ROOT_SETS[1].source_label,
        Some("erp_write")
    );
}

#[tokio::test]
async fn same_backend_mssql_startup_refuses_missing_swapped_and_wrong_access_mode_handles() {
    use same_backend_mssql_fixture as fixture;

    let read = mssql_read_only_handle().await.with_source_label("erp_read");
    let write = mssql_writable_handle().await.with_source_label("erp_write");
    let refuse = |erp_read: Database<MssqlBackend>, erp_write: Database<MssqlBackend>| {
        fixture::try_schema_builder(fixture::RootSetDatabases {
            erp_read,
            erp_write,
        })
        .err()
        .expect("schema refused")
    };

    // Missing labels.
    assert_eq!(
        refuse(mssql_read_only_handle().await, write.clone()),
        RootSetCompositionError::SourceLabelMissing {
            set: "erp_read",
            expected: "erp_read",
        }
    );
    assert_eq!(
        refuse(read.clone(), mssql_writable_handle().await),
        RootSetCompositionError::SourceLabelMissing {
            set: "erp_write",
            expected: "erp_write",
        }
    );

    // Swapped handles: the read set is refused the writable handle.
    assert_eq!(
        refuse(write.clone(), read.clone()),
        RootSetCompositionError::DatabasePolicyMismatch {
            set: "erp_read",
            expected: SchemaPolicy::ExternalReadOnly,
            actual: SchemaPolicy::ExternalWritable,
        }
    );

    // Swapped labels on handles of the right policy.
    assert_eq!(
        refuse(read.clone().with_source_label("erp_write"), write.clone()),
        RootSetCompositionError::SourceLabelMismatch {
            set: "erp_read",
            expected: "erp_read",
            actual: "erp_write".to_owned(),
        }
    );

    // The writable login relabelled as read-only is refused by its pool.
    let writable_as_read = mssql_writable_handle()
        .await
        .with_schema_policy(SchemaPolicy::ExternalReadOnly)
        .with_source_label("erp_read");
    assert_eq!(
        refuse(writable_as_read, write.clone()),
        RootSetCompositionError::DatabaseAccessModeMismatch {
            set: "erp_read",
            expected_writable: false,
            actual_writable: true,
        }
    );

    // A read-only pool declared writable is refused too.
    let read_as_writable = mssql_read_only_handle()
        .await
        .with_schema_policy(SchemaPolicy::ExternalWritable)
        .with_source_label("erp_write");
    assert_eq!(
        refuse(read.clone(), read_as_writable),
        RootSetCompositionError::DatabaseAccessModeMismatch {
            set: "erp_write",
            expected_writable: true,
            actual_writable: false,
        }
    );
}
