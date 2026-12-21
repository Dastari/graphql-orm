//! Compare generated roots with `#[Object]` and `#[Subscription]` twins.
//!
//! Each twin declares what the derive declares and calls the generated
//! resolver, so only the glue around the resolvers differs: async-graphql's
//! own on one side, the generated impls and `root_object` on the other.

use super::*;

use std::sync::{Arc, Mutex};

use async_graphql::dataloader::DataLoader;
use async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextResolve, ResolveInfo,
};
use async_graphql::{
    Context, EmptySubscription, ID, Object, ObjectType, PathSegment, Request, Response, Schema,
    ServerError, ServerResult, Subscription, SubscriptionType, ValidationMode, Value, Variables,
};
use graphql_orm::graphql::federation::{federation_authenticated, federation_requires_scopes};
#[cfg(not(feature = "_mssql"))]
use graphql_orm::graphql::filters::SearchInput;
use graphql_orm::graphql::input_validation::GeneratedInputValidation;
use graphql_orm::graphql::loaders::FederationKeyLoader;
use graphql_orm::graphql::orm::{
    AuthorizedScanInput, BoundedTransientInput, GraphqlAggregateResultRow, PageInput,
    SubscriptionFilterInput, transient_input_argument,
};
use graphql_orm::graphql::pagination::KeysetPageInput;
use graphql_orm::graphql::subscriptions::{
    ChangedPayload, ChangedWhereInput, changed_where_directive,
};
use serde_json::json;

const ID_A: &str = "11111111-1111-4111-8111-111111111111";

#[derive(Default)]
struct TwinQueries;

#[Object(name = "RootItemQueries")]
impl TwinQueries {
    /// Aggregate RootItem records
    #[graphql(name = "rootItemsAggregate", directive = federation_authenticated::apply())]
    async fn aggregate(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
        #[graphql(name = "groupBy", desc = "Group by")] group_by: Vec<RootItemAggregateField>,
        #[graphql(name = "metrics", desc = "Metrics")] metrics: Vec<RootItemAggregateMetricInput>,
        #[graphql(name = "groupLimit", desc = "Group limit")] group_limit: i32,
    ) -> async_graphql::Result<Vec<GraphqlAggregateResultRow>> {
        RootItemQueries
            .aggregate(ctx, filter, group_by, metrics, group_limit)
            .await
    }

    /// List RootItem records
    #[graphql(
        name = "rootItems",
        requires_scopes = "items.read items.use",
        directive = federation_authenticated::apply()
    )]
    async fn list(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
        #[graphql(name = "orderBy", desc = "Order by")] order_by: Option<Vec<RootItemOrderByInput>>,
        #[graphql(name = "page", desc = "Page")] page: Option<PageInput>,
    ) -> async_graphql::Result<RootItemConnection> {
        RootItemQueries.list(ctx, filter, order_by, page).await
    }

    /// Search RootItem records
    #[cfg(not(feature = "_mssql"))]
    #[graphql(
        name = "rootItemsSearch",
        requires_scopes = "items.read items.use",
        directive = federation_authenticated::apply()
    )]
    async fn search(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "search", desc = "Search")] search: SearchInput,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
        #[graphql(name = "page", desc = "Page")] page: Option<PageInput>,
    ) -> async_graphql::Result<RootItemSearchConnection> {
        RootItemQueries.search(ctx, search, filter, page).await
    }

    /// Page through RootItem records
    #[graphql(
        name = "rootItemsKeyset",
        requires_scopes = "items.read items.use",
        directive = federation_authenticated::apply()
    )]
    async fn keyset(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
        #[graphql(name = "orderBy", desc = "Order by")] order_by: Option<
            Vec<RootItemKeysetOrderByInput>,
        >,
        #[graphql(name = "page", desc = "Page")] page: KeysetPageInput,
    ) -> async_graphql::Result<RootItemConnection> {
        RootItemQueries.keyset(ctx, filter, order_by, page).await
    }

    /// Bounded forward authorization scan; continuation does not promise another visible row.
    #[graphql(
        name = "rootItemsScan",
        requires_scopes = "items.read items.use",
        directive = federation_authenticated::apply()
    )]
    async fn authorized_scan(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
        #[graphql(name = "page", desc = "Page")] page: AuthorizedScanInput,
    ) -> async_graphql::Result<RootItemAuthorizedScanPage> {
        RootItemQueries.authorized_scan(ctx, filter, page).await
    }

    /// Read one RootItem record
    #[graphql(
        name = "rootItem",
        requires_scopes = "items.read items.use",
        directive = federation_authenticated::apply()
    )]
    async fn get_by_id(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "id", desc = "Id")] id: uuid::Uuid,
    ) -> async_graphql::Result<Option<RootItem>> {
        RootItemQueries.get_by_id(ctx, id).await
    }

    #[graphql(entity)]
    async fn by_id(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "id")] id: uuid::Uuid,
    ) -> async_graphql::Result<Option<RootItem>> {
        RootItemQueries.__gom_federation_entity_0(ctx, id).await
    }

    #[graphql(entity)]
    async fn by_tenant_and_code(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "tenant")] tenant: String,
        #[graphql(name = "code")] code: i32,
    ) -> async_graphql::Result<Option<RootItem>> {
        RootItemQueries
            .__gom_federation_entity_1(ctx, tenant, code)
            .await
    }

    #[graphql(entity)]
    async fn by_node_id(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "NodeId")] node_id: ID,
    ) -> async_graphql::Result<Option<RootItem>> {
        RootItemQueries.__gom_federation_node_id(ctx, node_id).await
    }
}

#[derive(Default)]
struct TwinMutations;

#[Object(name = "RootItemMutations")]
impl TwinMutations {
    /// Create one RootItem record
    #[graphql(
        name = "createRootItem",
        requires_scopes = "items.write",
        requires_scopes = "items.admin items.use",
        directive = federation_authenticated::apply()
    )]
    async fn create(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "input", desc = "Input")] input: GraphQLCreateRootItemInput,
        #[graphql(
            name = "proof",
            desc = "Transient input for this request; never stored or published",
            secret,
            directive = transient_input_argument::apply()
        )]
        proof: BoundedTransientInput<ItemProof, 64, 1024>,
    ) -> async_graphql::Result<RootItemResult> {
        RootItemMutations.create(ctx, input, proof).await
    }

    /// Update one RootItem record
    #[graphql(
        name = "updateRootItem",
        requires_scopes = "items.write",
        requires_scopes = "items.admin items.use",
        directive = federation_authenticated::apply()
    )]
    async fn update(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "id", desc = "Id")] id: uuid::Uuid,
        #[graphql(name = "input", desc = "Input")] input: GraphQLUpdateRootItemInput,
        #[graphql(
            name = "expectedVersion",
            desc = "Apply only if the record's current managed version equals this value; otherwise fail with CONFLICT and write nothing"
        )]
        expected_version: Option<i64>,
    ) -> async_graphql::Result<RootItemResult> {
        RootItemMutations
            .update(ctx, id, input, expected_version)
            .await
    }

    /// Delete one RootItem record
    #[graphql(
        name = "deleteRootItem",
        requires_scopes = "items.write",
        requires_scopes = "items.admin items.use",
        directive = federation_authenticated::apply()
    )]
    async fn delete(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "id", desc = "Id")] id: uuid::Uuid,
        #[graphql(
            name = "expectedVersion",
            desc = "Apply only if the record's current managed version equals this value; otherwise fail with CONFLICT and write nothing"
        )]
        expected_version: Option<i64>,
    ) -> async_graphql::Result<RootItemResult> {
        RootItemMutations.delete(ctx, id, expected_version).await
    }

    /// Update matching RootItem records
    #[graphql(name = "updateRootItems", directive = federation_authenticated::apply())]
    async fn update_many(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
        #[graphql(name = "input", desc = "Input")] input: GraphQLUpdateRootItemInput,
    ) -> async_graphql::Result<UpdateRootItemsResult> {
        RootItemMutations.update_many(ctx, filter, input).await
    }

    /// Delete matching RootItem records
    #[graphql(name = "deleteRootItems", directive = federation_authenticated::apply())]
    async fn delete_many(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "where", desc = "Where")] filter: Option<RootItemWhereInput>,
    ) -> async_graphql::Result<DeleteRootItemsResult> {
        RootItemMutations.delete_many(ctx, filter).await
    }
}

#[cfg(not(feature = "_mssql"))]
mod placeholder {
    use super::*;

    pub struct TwinPartMutations;

    #[Object(name = "RootPartMutations")]
    impl TwinPartMutations {
        /// Unavailable placeholder: this entity serves no generated writes, and every request is refused
        #[graphql(name = "gomRootPartWritesUnavailable", visible = false)]
        async fn unavailable(&self) -> async_graphql::Result<bool> {
            Err("not under test".into())
        }
    }
}

/// Every registry value, apart from the Rust type name the twin cannot share.
fn assert_registry_parity<Generated: OutputType, Twin: OutputType>() {
    let mut generated = String::new();
    object_registry_entry::<Generated>(&mut generated);
    let mut twin = String::new();
    object_registry_entry::<Twin>(&mut twin);
    let twin = twin.replace(
        std::any::type_name::<Twin>(),
        std::any::type_name::<Generated>(),
    );
    for (generated, twin) in generated.lines().zip(twin.lines()) {
        assert_eq!(generated, twin);
    }
    assert_eq!(generated, twin);
}

#[test]
fn generated_roots_register_as_the_attribute_macro_does() {
    assert_registry_parity::<RootItemQueries, TwinQueries>();
    assert_registry_parity::<RootItemMutations, TwinMutations>();
    #[cfg(not(feature = "_mssql"))]
    assert_registry_parity::<RootPartMutations, placeholder::TwinPartMutations>();
    assert_eq!(
        schema::<RootItemQueries, RootItemMutations>(STRICT, None, None).sdl(),
        schema::<TwinQueries, TwinMutations>(STRICT, None, None).sdl(),
    );
}

#[derive(Default)]
struct TwinItemSubscriptions;

#[Subscription(name = "RootItemSubscriptions")]
impl TwinItemSubscriptions {
    /// Observe changes to RootItem records Payload selections support persisted subscribable scalars only; relation/computed/custom selections are rejected. Subscriber authority is rechecked on an event-independent jittered timer: definite denial ends with FORBIDDEN and host failures with SUBSCRIPTION_CONTINUITY_LOST. Per-event denials silently suppress events. Select exactly one root occurrence per operation. Refresh authorized queries for richer data.
    #[graphql(name = "rootItemChanged", directive = federation_authenticated::apply())]
    async fn on_changed(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "filter", desc = "Filter")] filter: Option<SubscriptionFilterInput>,
        #[graphql(name = "key", desc = "Exact complete primary key to observe")] key: Option<
            uuid::Uuid,
        >,
        #[graphql(
            name = "keys",
            desc = "Complete primary keys to observe, at most Database::subscription_key_limit (default 500); duplicates are ignored, an empty list matches nothing, and it cannot be combined with key"
        )]
        keys: Option<Vec<uuid::Uuid>>,
    ) -> async_graphql::Result<
        impl graphql_orm::futures::Stream<
            Item = async_graphql::Result<ChangedPayload<RootItemChangedEvent>>,
        >,
    > {
        RootItemSubscriptions
            .on_changed(ctx, filter, key, keys)
            .await
    }
}

#[derive(Default)]
struct TwinFeedSubscriptions;

#[Subscription(name = "RootFeedSubscriptions")]
impl TwinFeedSubscriptions {
    /// Observe changes to RootFeed records Payload selections support persisted subscribable scalars only; relation/computed/custom selections are rejected. Subscriber authority is rechecked on an event-independent jittered timer: definite denial ends with FORBIDDEN and host failures with SUBSCRIPTION_CONTINUITY_LOST. Per-event denials silently suppress events. Select exactly one root occurrence per operation. Refresh authorized queries for richer data.
    #[allow(clippy::too_many_arguments)]
    #[graphql(
        name = "rootFeedChanged",
        directive = federation_requires_scopes::apply(vec![vec![String::from("feeds.read")]]),
        directive = federation_authenticated::apply(),
        directive = changed_where_directive::apply(
            vec![format!("channel:{}", <String as OutputType>::type_name())],
            String::from("eq"),
            String::from("in"),
            graphql_orm::db::DEFAULT_SUBSCRIPTION_KEY_LIMIT as u32,
        ),
    )]
    async fn on_changed(
        &self,
        ctx: &Context<'_>,
        #[graphql(name = "filter", desc = "Filter")] filter: Option<SubscriptionFilterInput>,
        #[graphql(name = "key", desc = "Exact complete primary key to observe")] key: Option<
            String,
        >,
        #[graphql(
            name = "keys",
            desc = "Complete primary keys to observe, at most Database::subscription_key_limit (default 500); duplicates are ignored, an empty list matches nothing, and it cannot be combined with key"
        )]
        keys: Option<Vec<String>>,
        #[graphql(
            name = "started",
            desc = "Send one frame with Started true once the stream is authorized and listening; every change committed after it is delivered"
        )]
        started: Option<bool>,
        #[graphql(
            name = "after",
            desc = "Resume from an opaque Changed cursor on the same server"
        )]
        after: Option<String>,
        #[graphql(
            name = "where",
            desc = "Restrict delivery by channel. Use eq or a list with in on each field. All predicates must match."
        )]
        where_input: Option<ChangedWhereInput>,
    ) -> async_graphql::Result<
        impl graphql_orm::futures::Stream<
            Item = async_graphql::Result<ChangedPayload<RootFeedChangedFrame>>,
        >,
    > {
        RootFeedSubscriptions
            .on_changed(ctx, filter, key, keys, started, after, where_input)
            .await
    }
}

fn assert_subscription_registry_parity<Generated: SubscriptionType, Twin: SubscriptionType>() {
    let mut generated = String::new();
    subscription_registry_entry::<Generated>(&mut generated);
    let mut twin = String::new();
    subscription_registry_entry::<Twin>(&mut twin);
    let twin = twin.replace(
        std::any::type_name::<Twin>(),
        std::any::type_name::<Generated>(),
    );
    for (generated, twin) in generated.lines().zip(twin.lines()) {
        assert_eq!(generated, twin);
    }
    assert_eq!(generated, twin);
}

#[test]
fn generated_subscription_roots_register_as_the_attribute_macro_does() {
    assert_subscription_registry_parity::<RootItemSubscriptions, TwinItemSubscriptions>();
    assert_subscription_registry_parity::<RootFeedSubscriptions, TwinFeedSubscriptions>();
    assert_eq!(
        Schema::build(RootFeedQueries, RootFeedMutations, RootFeedSubscriptions)
            .finish()
            .sdl(),
        Schema::build(RootFeedQueries, RootFeedMutations, TwinFeedSubscriptions)
            .finish()
            .sdl(),
    );
}

/// Records every field the executor resolves, and fails one of them. The
/// generated entity fields cannot fail on request, and a nested failure is
/// what nulls a parent.
#[derive(Clone, Default)]
struct Fields {
    seen: Arc<Mutex<Vec<String>>>,
    failing: Option<&'static str>,
}

impl ExtensionFactory for Fields {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(self.clone())
    }
}

#[graphql_orm::async_graphql::async_trait::async_trait]
impl Extension for Fields {
    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        let path = info.path_node.to_string();
        self.seen.lock().unwrap().push(format!(
            "{path}: {}.{} -> {}",
            info.parent_type, info.name, info.return_type
        ));
        if self.failing == Some(path.as_str()) {
            return Err(ServerError::new("injected failure", None));
        }
        next.run(ctx, info).await
    }
}

/// What checks a request before a root's dispatch does.
#[derive(Clone, Copy, Debug)]
struct Checks {
    mode: ValidationMode,
    /// Install `GeneratedInputValidation`, as a generated schema does.
    inputs: bool,
}

/// Nothing: the dispatch alone refuses an invalid argument.
const DISPATCH_ONLY: Checks = Checks {
    mode: ValidationMode::Fast,
    inputs: false,
};
const FAST: Checks = Checks {
    mode: ValidationMode::Fast,
    inputs: true,
};
const STRICT: Checks = Checks {
    mode: ValidationMode::Strict,
    inputs: true,
};

/// One root per operation, so no sibling root can answer for it.
fn schema<Query, Mutation>(
    checks: Checks,
    database: Option<Database>,
    fields: Option<Fields>,
) -> Schema<Query, Mutation, EmptySubscription>
where
    Query: ObjectType + Default + 'static,
    Mutation: ObjectType + Default + 'static,
{
    let mut builder = Schema::build(Query::default(), Mutation::default(), EmptySubscription)
        .validation_mode(checks.mode)
        .enable_federation();
    if checks.inputs {
        builder = builder.extension(GeneratedInputValidation);
    }
    if let Some(database) = database {
        // What the generated schema builder registers for `_entities`.
        builder = builder
            .data(DataLoader::new(
                FederationKeyLoader::<RootItem, _>::new(database.clone()),
                tokio::spawn,
            ))
            .data(database);
    }
    if let Some(fields) = fields {
        builder = builder.extension(fields);
    }
    builder.finish()
}

/// One request sent to the generated roots and to the twins.
struct Case {
    name: &'static str,
    document: &'static str,
    variables: serde_json::Value,
    scopes: &'static [&'static str],
    failing: Option<&'static str>,
    /// Text the response must contain, so that two schemas failing for an
    /// unrelated reason do not count as parity.
    expect: &'static str,
}

impl Case {
    fn new(name: &'static str, document: &'static str, expect: &'static str) -> Self {
        Self {
            name,
            document,
            variables: json!({ "id": ID_A }),
            scopes: &[],
            failing: None,
            expect,
        }
    }

    fn variables(mut self, variables: serde_json::Value) -> Self {
        self.variables = variables;
        self
    }

    fn scopes(mut self, scopes: &'static [&'static str]) -> Self {
        self.scopes = scopes;
        self
    }

    fn request(&self) -> Request {
        let request =
            Request::new(self.document).variables(Variables::from_json(self.variables.clone()));
        if self.scopes.is_empty() {
            return request;
        }
        request.data(
            AuthSubject::builder("reader")
                .scopes(self.scopes.iter().map(ToString::to_string).collect())
                .build(),
        )
    }

    /// The response and, sorted because siblings resolve concurrently, every
    /// resolved field.
    async fn run<Query, Mutation>(
        &self,
        checks: Checks,
        database: Option<Database>,
    ) -> (serde_json::Value, Vec<String>)
    where
        Query: ObjectType + Default + 'static,
        Mutation: ObjectType + Default + 'static,
    {
        let fields = Fields {
            failing: self.failing,
            ..Fields::default()
        };
        let response = schema::<Query, Mutation>(checks, database, Some(fields.clone()))
            .execute(self.request())
            .await;
        let mut seen = std::mem::take(&mut *fields.seen.lock().unwrap());
        seen.sort();
        (serde_json::to_value(&response).unwrap(), seen)
    }
}

fn entities(name: &'static str, representation: serde_json::Value, expect: &'static str) -> Case {
    Case::new(
        name,
        "query($r: [_Any!]!) { found: _entities(representations: $r) { __typename ... on RootItem { name code } } }",
        expect,
    )
    .variables(json!({ "r": [representation] }))
}

/// Cases that end before the database, so every backend runs them.
fn cases_without_database() -> Vec<Case> {
    const UPDATE: &str = "mutation($id: UUID!, $version: Int) { changed: updateRootItem(id: $id, input: { name: \"x\" }, expectedVersion: $version) { success } }";
    vec![
        Case::new(
            "invalid required argument",
            "{ picked: rootItem(id: \"nope\") { id } }",
            "Failed to parse \\\"UUID\\\"",
        ),
        Case::new(
            "invalid argument from a variable",
            "query($id: UUID!) { picked: rootItem(id: $id) { id } }",
            "Failed to parse \\\"UUID\\\"",
        )
        .variables(json!({ "id": "nope" })),
        Case::new(
            "invalid argument in a fragment",
            "query { ...Part } fragment Part on RootItemQueries { rootItem(id: \"nope\") { id } }",
            "Failed to parse \\\"UUID\\\"",
        ),
        Case::new("missing argument", "{ rootItem { id } }", "\"errors\""),
        Case::new("null argument", "{ rootItem(id: null) { id } }", "\"errors\""),
        Case::new(
            "missing variable",
            "query($id: UUID) { rootItem(id: $id) { id } }",
            "\"errors\"",
        )
        .variables(json!({})),
        Case::new(
            "unknown argument",
            "query($id: UUID!) { rootItem(id: $id, nope: 1) { id } }",
            "\"errors\"",
        ),
        Case::new(
            "invalid optional variable",
            UPDATE,
            "\"errors\"",
        )
        .variables(json!({ "id": ID_A, "version": "two" })),
        Case::new(
            "invalid optional filter",
            "{ rootItems(where: 5) { edges { cursor } } }",
            "\"errors\"",
        ),
        Case::new(
            "two invalid arguments",
            "mutation { updateRootItem(expectedVersion: \"two\", id: \"nope\", input: {}) { success } }",
            "\"errors\"",
        ),
        Case::new(
            "invalid secret argument",
            "mutation($n: String!) { createRootItem(input: { tenant: \"west\", code: 1, name: \"x\" }, proof: { nonce: $n }) { success } }",
            "size limit",
        )
        .variables(json!({ "n": "n".repeat(200) })),
        Case::new(
            "denied read",
            "query($id: UUID!) { picked: rootItem(id: $id) { id } }",
            "UNAUTHENTICATED",
        ),
        Case::new(
            "denied write",
            "mutation($id: UUID!) { deleteRootItem(id: $id, expectedVersion: 3) { success } }",
            "UNAUTHENTICATED",
        ),
        Case::new("write without input validation", UPDATE, "INPUT_VALIDATION_REQUIRED"),
        Case::new(
            "missing scope",
            "query($id: UUID!) { rootItem(id: $id) { id } }",
            "FORBIDDEN",
        )
        .scopes(&["items.read"]),
        Case::new(
            "missing database",
            "query($id: UUID!) { rootItem(id: $id) { id } }",
            "INTERNAL_ERROR",
        )
        .scopes(&["items.read", "items.use"]),
        Case::new("query typename", "{ __typename kind: __typename }", "RootItemQueries"),
        Case::new("mutation typename", "mutation { __typename }", "RootItemMutations"),
        Case::new(
            "typename beside a failure",
            "{ __typename rootItem(id: \"nope\") { id } }",
            "Failed to parse \\\"UUID\\\"",
        ),
        Case::new("unknown field", "{ rootMissing { id } }", "rootMissing"),
        Case::new(
            "unknown mutation field",
            "mutation { rootMissing { id } }",
            "rootMissing",
        ),
        Case::new(
            "skipped field",
            "query($id: UUID!) { __typename rootItem(id: $id) @skip(if: true) { id } }",
            "RootItemQueries",
        ),
        Case::new(
            "introspection",
            "{ __schema { queryType { fields { name args { name description } } } mutationType { fields { name description } } } }",
            "Group limit",
        ),
        entities(
            "representation without typename",
            json!({ "id": ID_A }),
            "must be an existing string",
        ),
        entities(
            "representation with a numeric typename",
            json!({ "__typename": 5, "id": ID_A }),
            "must be an existing string",
        ),
        entities("representation that is no object", json!("x"), "Entity not found"),
        entities(
            "representation of another type",
            json!({ "__typename": "Other", "id": ID_A }),
            "Entity not found",
        ),
        entities(
            "representation with half a key",
            json!({ "__typename": "RootItem", "tenant": "west" }),
            "Entity not found",
        ),
        entities(
            "representation with an unparsable key",
            json!({ "__typename": "RootItem", "id": "nope" }),
            "Entity not found",
        ),
        entities(
            "denied representation",
            json!({ "__typename": "RootItem", "id": ID_A }),
            "UNAUTHENTICATED",
        ),
        entities(
            "denied representation by two keys",
            json!({ "__typename": "RootItem", "tenant": "west", "code": 7 }),
            "UNAUTHENTICATED",
        ),
    ]
}

#[tokio::test]
async fn generated_roots_resolve_as_the_attribute_macro_does() {
    for case in cases_without_database() {
        for checks in [STRICT, FAST, DISPATCH_ONLY] {
            let generated = case
                .run::<RootItemQueries, RootItemMutations>(checks, None)
                .await;
            let twin = case.run::<TwinQueries, TwinMutations>(checks, None).await;
            assert_eq!(generated, twin, "{} ({checks:?})", case.name);
            // Earlier checks refuse some of these before the dispatch can.
            if !checks.inputs {
                let response = generated.0.to_string();
                assert!(response.contains(case.expect), "{}: {response}", case.name);
            }
        }
    }
}

/// The only error, and the response path it names.
fn only_error(response: &Response) -> (&str, &[PathSegment]) {
    assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
    (&response.errors[0].message, &response.errors[0].path)
}

/// Optional arguments narrow an operation: `where` limits the rows and
/// `expectedVersion` makes a write conditional. Fast validation leaves the
/// check to the dispatch, which must refuse an invalid value rather than
/// resolve as if the caller had left it out.
#[tokio::test]
async fn an_invalid_optional_argument_is_never_treated_as_absent() {
    let schema = schema::<RootItemQueries, RootItemMutations>(DISPATCH_ONLY, None, None);
    const UNVALIDATED: &str = "INPUT_VALIDATION_REQUIRED";
    const DENIED: &str = "UNAUTHENTICATED";
    for (field, arguments, optional, selection, absent) in [
        (
            "rootItems",
            "",
            "where: { code: { eq: \"x\" } }",
            "edges { cursor }",
            UNVALIDATED,
        ),
        (
            "updateRootItem",
            "id: $id, input: { name: \"x\" }",
            "expectedVersion: \"two\"",
            "success",
            UNVALIDATED,
        ),
        (
            "deleteRootItem",
            "id: $id",
            "expectedVersion: \"two\"",
            "success",
            DENIED,
        ),
        (
            "deleteRootItems",
            "",
            "where: { code: { eq: \"x\" } }",
            "success",
            UNVALIDATED,
        ),
    ] {
        let kind = if field == "rootItems" {
            "query"
        } else {
            "mutation"
        };
        let request = |arguments: &str| {
            Request::new(format!(
                "{kind}($id: UUID) {{ {field}({arguments}) {{ {selection} }} }}"
            ))
            .variables(Variables::from_json(json!({ "id": ID_A })))
        };
        // Without the argument the resolver runs, and refuses this caller.
        let control = if arguments.is_empty() {
            "where: null"
        } else {
            arguments
        };
        let response = schema.execute(request(control)).await;
        let response = serde_json::to_value(&response).unwrap();
        assert_eq!(
            response["errors"][0]["extensions"]["code"], absent,
            "{response}"
        );

        let response = schema
            .execute(request(&format!("{arguments} {optional}")))
            .await;
        let (message, path) = only_error(&response);
        assert!(message.contains("\"Int"), "{field}: {message}");
        assert_eq!(path, [PathSegment::Field(field.into())]);
        assert!(response.errors[0].extensions.is_none(), "{response:?}");
    }
}

/// With one query root no sibling reports the malformed representation.
#[tokio::test]
async fn a_single_query_root_refuses_a_representation_without_typename() {
    let schema = schema::<RootItemQueries, RootItemMutations>(DISPATCH_ONLY, None, None);
    for representation in [json!({ "id": ID_A }), json!({ "__typename": 5 })] {
        let case = entities("", representation, "");
        let response = schema.execute(case.request()).await;
        assert_eq!(
            only_error(&response).0,
            "\"__typename\" must be an existing string."
        );
    }
}

#[cfg(feature = "sqlite")]
mod with_database {
    use super::super::dispatch::{Calls, ITEM, PolicyRefuses, database, subject};
    use super::*;
    use graphql_orm::futures::{StreamExt, future::BoxFuture};
    use graphql_orm::graphql::subscriptions::GeneratedSubscriptionAdmission;

    const READ: &[&str] = &["items.read", "items.use"];
    const WRITE: &[&str] = &["items.write"];

    /// Allows every row, so an authorized write reaches the database.
    struct EveryRow;

    impl RowPolicy for EveryRow {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
            Box::pin(async { Ok(ReadVisibility::Unrestricted) })
        }

        fn can_read_row<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }

        fn can_write_row<'a>(
            &'a self,
            _: Option<&'a Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn std::any::Any + Send + Sync),
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    async fn writable(calls: &Calls) -> Database {
        let mut database = database(calls).await;
        database.set_row_policy(EveryRow);
        database
    }

    /// Responses that carry rows: selections, `_entities` and what a failed
    /// field or selection leaves of its parents.
    #[tokio::test]
    async fn rows_and_null_propagation_match_the_attribute_macro() {
        const POINT: &str = "query($id: UUID!) { picked: rootItem(id: $id) { id label: name } }";
        const LIST: &str = "{ rootItems { edges { cursor node { id name } } } }";
        let failing = |name, document, path, expect| {
            let mut case = Case::new(name, document, expect);
            case.failing = Some(path);
            case
        };
        let item = |fields: serde_json::Value| {
            let mut representation = json!({ "__typename": "RootItem" });
            representation
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            representation
        };
        let reads = [
            Case::new("row", POINT, "\"label\":\"lamp\""),
            Case::new("no row", POINT, "\"picked\":null")
                .variables(json!({ "id": "22222222-2222-4222-8222-222222222222" })),
            Case::new("list", LIST, "\"name\":\"lamp\""),
            Case::new(
                "fragments and aliases",
                "query($id: UUID!) { __typename ...Part ... on RootItemQueries { two: rootItem(id: $id) { __typename } } } fragment Part on RootItemQueries { one: rootItem(id: $id) { name } }",
                "\"one\":{\"name\":\"lamp\"}",
            ),
            Case::new(
                "failure beside a row",
                "query($id: UUID!) { good: rootItem(id: $id) { name } bad: rootItem(id: \"nope\") { name } }",
                "\"good\":{\"name\":\"lamp\"}",
            ),
            failing("root failure", POINT, "picked", "injected failure"),
            failing(
                "nested failure under a nullable root",
                POINT,
                "picked.label",
                "injected failure",
            ),
            failing(
                "nested failure under a required root",
                LIST,
                "rootItems.edges.0.node.name",
                "injected failure",
            ),
            entities(
                "entity by id",
                item(json!({ "id": ITEM })),
                "\"name\":\"lamp\"",
            ),
            entities(
                "entity by two keys",
                item(json!({ "tenant": "west", "code": 7 })),
                "\"name\":\"lamp\"",
            ),
            entities(
                "the longest key wins",
                item(json!({ "id": ITEM, "tenant": "west", "code": 8 })),
                "\"found\":[null]",
            ),
            entities(
                "an unparsable key leaves the next one",
                item(json!({ "id": ITEM, "tenant": "west", "code": "x" })),
                "\"name\":\"lamp\"",
            ),
            entities(
                "nothing found",
                item(json!({ "tenant": "east", "code": 7 })),
                "\"found\":[null]",
            ),
        ];
        // A selection that cannot be resolved fails its whole object, which
        // nulls a nullable root. Only an unchecked request gets that far. The
        // second case deletes the row, so it stays last.
        let failed_selections = [
            Case::new(
                "nullable root with a failed selection",
                "query($id: UUID!) { __typename picked: rootItem(id: $id) { id ...Missing } }",
                "\"picked\":null",
            )
            .scopes(READ),
            Case::new(
                "required root with a failed selection",
                "mutation($id: UUID!) { __typename deleteRootItem(id: $id) { success ...Missing } }",
                "Unknown fragment",
            )
            .scopes(WRITE),
        ];
        let calls = [Calls::default(), Calls::default()];
        let databases = [writable(&calls[0]).await, writable(&calls[1]).await];
        let runs = reads
            .into_iter()
            .map(|case| (case.scopes(READ), &[STRICT, FAST][..]))
            .chain(failed_selections.map(|case| (case, &[DISPATCH_ONLY][..])));
        for (case, checks) in runs {
            for checks in checks {
                let generated = case
                    .run::<RootItemQueries, RootItemMutations>(*checks, Some(databases[0].clone()))
                    .await;
                let twin = case
                    .run::<TwinQueries, TwinMutations>(*checks, Some(databases[1].clone()))
                    .await;
                assert_eq!(generated, twin, "{} ({checks:?})", case.name);
                let response = generated.0.to_string();
                assert!(response.contains(case.expect), "{}: {response}", case.name);
                assert_eq!(calls[0].take(), calls[1].take(), "{}", case.name);
            }
        }
        // A refused entity is a resolver error, at the aliased path.
        let refused = |schema: Request| schema.data(subject(READ)).data(PolicyRefuses);
        let case = Case::new("policy refusal", POINT, "");
        let generated =
            schema::<RootItemQueries, RootItemMutations>(STRICT, Some(databases[0].clone()), None)
                .execute(refused(case.request()))
                .await;
        let twin = schema::<TwinQueries, TwinMutations>(STRICT, Some(databases[1].clone()), None)
            .execute(refused(case.request()))
            .await;
        assert_eq!(
            only_error(&generated).1,
            [PathSegment::Field("picked".into())]
        );
        assert_eq!(
            serde_json::to_value(&generated).unwrap(),
            serde_json::to_value(&twin).unwrap()
        );
    }

    /// An allowed caller with an invalid filter or version changes nothing.
    #[tokio::test]
    async fn an_invalid_optional_argument_never_writes() {
        let calls = Calls::default();
        let database = writable(&calls).await;
        for checks in [FAST, DISPATCH_ONLY] {
            let schema =
                schema::<RootItemQueries, RootItemMutations>(checks, Some(database.clone()), None);
            for document in [
                "mutation($id: UUID!) { deleteRootItem(id: $id, expectedVersion: \"two\") { success } }",
                "mutation($id: UUID!) { updateRootItem(id: $id, input: { name: \"x\" }, expectedVersion: \"two\") { success } }",
                "mutation { updateRootItems(where: { code: { eq: \"x\" } }, input: { name: \"x\" }) { success } }",
                "mutation { deleteRootItems(where: { code: { eq: \"x\" } }) { success } }",
            ] {
                let case = Case::new("", document, "").scopes(WRITE);
                let response = schema.execute(case.request()).await;
                assert_eq!(response.errors.len(), 1, "{document}: {response:?}");
                assert_eq!(calls.take(), Vec::<String>::new(), "{document}");
                let row = RootItem::find_by_id(&database, &ITEM.parse().unwrap())
                    .await
                    .unwrap()
                    .expect("the row is still there");
                assert_eq!((row.name.as_str(), row.version), ("lamp", 0), "{document}");
                calls.take();
            }
        }
        // The same caller without the version does delete the row.
        let case = Case::new(
            "",
            "mutation($id: UUID!) { deleteRootItem(id: $id) { success } }",
            "",
        )
        .scopes(WRITE);
        let response = schema::<RootItemQueries, RootItemMutations>(
            DISPATCH_ONLY,
            Some(database.clone()),
            None,
        )
        .execute(case.request())
        .await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert!(
            RootItem::find_by_id(&database, &ITEM.parse().unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }

    async fn feed_database(calls: &Calls) -> Database {
        let mut database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        database.set_entity_policy(calls.clone());
        database.set_row_policy(EveryRow);
        graphql_orm::sqlx::query(
            "CREATE TABLE root_feeds (\
                id TEXT PRIMARY KEY NOT NULL, \
                channel TEXT NOT NULL\
            )",
        )
        .execute(database.pool())
        .await
        .unwrap();
        database
    }

    fn feed_schema<S: SubscriptionType + Default + 'static>(
        checks: Checks,
        database: Option<Database>,
        fields: Option<Fields>,
    ) -> Schema<RootFeedQueries, RootFeedMutations, S> {
        let mut builder = Schema::build(RootFeedQueries, RootFeedMutations, S::default())
            .validation_mode(checks.mode)
            .extension(GeneratedSubscriptionAdmission(vec!["rootFeedChanged"]));
        if checks.inputs {
            builder = builder.extension(GeneratedInputValidation);
        }
        if let Some(database) = database {
            builder = builder.data(database);
        }
        if let Some(fields) = fields {
            builder = builder.extension(fields);
        }
        builder.finish()
    }

    async fn next_frame(
        stream: &mut (impl graphql_orm::futures::Stream<Item = Response> + Unpin),
    ) -> serde_json::Value {
        let response = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
            .await
            .expect("subscription frame timed out")
            .expect("subscription ended before the expected frame");
        serde_json::to_value(response).unwrap()
    }

    async fn first_subscription_frame<S: SubscriptionType + Default + 'static>(
        checks: Checks,
        database: Option<Database>,
        request: Request,
    ) -> (serde_json::Value, Vec<String>) {
        let fields = Fields {
            seen: Arc::default(),
            failing: None,
        };
        let schema = feed_schema::<S>(checks, database, Some(fields.clone()));
        let mut stream = schema.execute_stream(request);
        let response = next_frame(&mut stream).await;
        let seen = std::mem::take(&mut *fields.seen.lock().unwrap());
        (response, seen)
    }

    #[tokio::test]
    async fn generated_subscription_roots_stream_as_the_attribute_macro_does() {
        const SUB: &str = "subscription { live: rootFeedChanged(started: true, where: { channel: { eq: \"alpha\" } }) { started action id rootFeed { id channel } } }";
        const BAD_ARG: &str =
            "subscription { live: rootFeedChanged(started: \"yes\") { started } }";
        const UNKNOWN: &str = "subscription { rootMissingChanged { id } }";
        let feed_scopes: &[&str] = &["feeds.read"];

        // Error and authorization paths without a database or with a refusing policy.
        for checks in [STRICT, FAST, DISPATCH_ONLY] {
            for (name, doc, scopes, with_db, refuse_policy, expect) in [
                (
                    "invalid argument",
                    BAD_ARG,
                    Some(feed_scopes),
                    true,
                    false,
                    "errors",
                ),
                ("unauthenticated", SUB, None, true, false, "UNAUTHENTICATED"),
                (
                    "missing scope",
                    SUB,
                    Some(&["other.read"][..]),
                    true,
                    false,
                    "FORBIDDEN",
                ),
                (
                    "policy refusal",
                    SUB,
                    Some(feed_scopes),
                    true,
                    true,
                    "FORBIDDEN",
                ),
                (
                    "missing database",
                    SUB,
                    Some(feed_scopes),
                    false,
                    false,
                    "INTERNAL_ERROR",
                ),
                (
                    "unknown field",
                    UNKNOWN,
                    Some(feed_scopes),
                    false,
                    false,
                    "rootMissingChanged",
                ),
            ] {
                let calls = [Calls::default(), Calls::default()];
                let dbs = if with_db {
                    [
                        Some(feed_database(&calls[0]).await),
                        Some(feed_database(&calls[1]).await),
                    ]
                } else {
                    [None, None]
                };
                let make_request = || {
                    let mut req = Request::new(doc);
                    if let Some(scopes) = scopes {
                        req = req.data(subject(scopes));
                    }
                    if refuse_policy {
                        req = req.data(PolicyRefuses);
                    }
                    req
                };
                let generated = first_subscription_frame::<RootFeedSubscriptions>(
                    checks,
                    dbs[0].clone(),
                    make_request(),
                )
                .await;
                let twin = first_subscription_frame::<TwinFeedSubscriptions>(
                    checks,
                    dbs[1].clone(),
                    make_request(),
                )
                .await;
                assert_eq!(generated, twin, "{name} ({checks:?})");
                assert_eq!(calls[0].take(), calls[1].take(), "{name} ({checks:?})");
                let body = generated.0.to_string();
                assert!(
                    generated.0["errors"].is_array(),
                    "{name} ({checks:?}): {body}"
                );
                if matches!(checks.mode, ValidationMode::Strict)
                    || (checks.inputs && name != "unknown field")
                    || (!checks.inputs && name == "unknown field")
                {
                    assert!(body.contains(expect), "{name} ({checks:?}): {body}");
                }
            }
        }

        // Live stream: started frame, committed change frame, and injected resolve failure.
        for failing in [None, Some("live")] {
            let calls = [Calls::default(), Calls::default()];
            let dbs = [
                feed_database(&calls[0]).await,
                feed_database(&calls[1]).await,
            ];
            let fields = [
                Fields {
                    seen: Arc::default(),
                    failing,
                },
                Fields {
                    seen: Arc::default(),
                    failing,
                },
            ];
            let generated_schema = feed_schema::<RootFeedSubscriptions>(
                STRICT,
                Some(dbs[0].clone()),
                Some(fields[0].clone()),
            );
            let twin_schema = feed_schema::<TwinFeedSubscriptions>(
                STRICT,
                Some(dbs[1].clone()),
                Some(fields[1].clone()),
            );
            let mut generated_stream =
                generated_schema.execute_stream(Request::new(SUB).data(subject(feed_scopes)));
            let mut twin_stream =
                twin_schema.execute_stream(Request::new(SUB).data(subject(feed_scopes)));

            let g_started = next_frame(&mut generated_stream).await;
            let t_started = next_frame(&mut twin_stream).await;
            assert_eq!(g_started, t_started, "started frame failing={failing:?}");
            assert_eq!(
                std::mem::take(&mut *fields[0].seen.lock().unwrap()),
                std::mem::take(&mut *fields[1].seen.lock().unwrap()),
                "started ResolveInfo failing={failing:?}"
            );
            if failing.is_none() {
                assert!(
                    g_started.to_string().contains("\"started\":true"),
                    "{g_started}"
                );
                for db in &dbs {
                    RootFeed::insert(
                        db,
                        CreateRootFeedInput {
                            id: "f-1".into(),
                            channel: "alpha".into(),
                        },
                    )
                    .await
                    .unwrap();
                }
                let g_event = next_frame(&mut generated_stream).await;
                let t_event = next_frame(&mut twin_stream).await;
                assert_eq!(g_event, t_event, "live event frame");
                assert!(
                    g_event.to_string().contains("\"channel\":\"alpha\""),
                    "{g_event}"
                );
                assert_eq!(
                    std::mem::take(&mut *fields[0].seen.lock().unwrap()),
                    std::mem::take(&mut *fields[1].seen.lock().unwrap()),
                    "live ResolveInfo"
                );
            } else {
                assert!(
                    g_started.to_string().contains("injected failure"),
                    "{g_started}"
                );
            }
            assert_eq!(
                calls[0].take(),
                calls[1].take(),
                "callbacks failing={failing:?}"
            );
        }
    }
}
