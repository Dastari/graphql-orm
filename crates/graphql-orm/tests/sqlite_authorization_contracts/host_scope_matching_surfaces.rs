// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]
//! Host scope matching across the remaining authorization surfaces (#207).
//!
//! - `#[graphql_orm_custom_operations]` roots match their declared scopes
//!   with the host matcher; on a hand-built schema without it they fall back
//!   to exact matching unless the resolver calls
//!   `Database::admit_scope_matching`.
//! - Argument scope templates are expanded before the matcher is asked.
//! - Keyset pages and relation traversal follow the matcher for their
//!   declared scopes, aggregates for the entity policy's, and a field policy
//!   still refuses what it refuses.
//!
//! Every scope string and rule here is test-local.
use graphql_orm::async_graphql::{Context, Request, Response, Schema, SimpleObject};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::{ScopeMatchError, ScopeMatchRequest, ScopeMatcher, ScopeMatching};
use graphql_orm::prelude::*;
use std::any::Any;

/// A granted `<prefix>.<action>` covers every required
/// `<prefix>.<...>.<action>`; `admin.all` covers everything.
struct Hierarchy;

impl ScopeMatcher for Hierarchy {
    fn matches(&self, request: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
        let required = request.required_scope();
        Ok(request.granted_scopes().iter().any(|granted| {
            if granted == "admin.all" || granted == required {
                return true;
            }
            let (Some((granted_prefix, granted_action)), Some((required_prefix, required_action))) =
                (granted.rsplit_once('.'), required.rsplit_once('.'))
            else {
                return false;
            };
            granted_action == required_action
                && required_prefix
                    .strip_prefix(granted_prefix)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        }))
    }
}

#[derive(
    SimpleObject,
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
    table = "host_surface_folders",
    plural = "HostSurfaceFolders",
    default_sort = "id ASC"
)]
#[graphql_orm(operation_authorization(
    categories = ["single_read"],
    any_scopes = [["org.folders.read"]]
))]
struct HostSurfaceFolder {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    label: String,
    #[graphql(skip)]
    #[relation(target = "HostSurfaceItem", from = "id", to = "folder_id", multiple)]
    items: Vec<HostSurfaceItem>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "host_surface_items",
    plural = "HostSurfaceItems",
    default_sort = "id ASC",
    keyset = "id asc",
    aggregate = true
)]
#[graphql_orm(
    operation_authorization(
        categories = ["single_read"],
        all_scope_templates = ["org.items.{id}.read"]
    ),
    operation_authorization(
        categories = ["list", "keyset_list"],
        any_scopes = [["org.items.read"]]
    )
)]
struct HostSurfaceItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    folder_id: String,
    label: String,
    secret: String,
    #[filterable(type = "number")]
    #[sortable]
    weight: i64,
}

#[derive(Default)]
struct HostReports;

#[graphql_orm_custom_operations(kind = "query")]
#[graphql_orm::async_graphql::Object]
impl HostReports {
    /// Returns a report behind fixed scopes.
    #[graphql_orm(all_scopes = ["org.reports.read"])]
    async fn host_report(&self) -> String {
        "report".to_owned()
    }

    /// Returns a report once the serving database's scope matching is
    /// confirmed, as a resolver reaching non-ORM resources must.
    #[graphql_orm(any_scopes = [["org.reports.read"]])]
    async fn admitted_report(&self, ctx: &Context<'_>) -> async_graphql::Result<String> {
        ctx.data::<Database>()?.admit_scope_matching(ctx)?;
        Ok("admitted".to_owned())
    }
}

#[derive(Default)]
struct HostReportWrites;

#[graphql_orm_custom_operations(kind = "mutation", all_scopes = ["org.reports.write"])]
#[graphql_orm::async_graphql::Object]
impl HostReportWrites {
    /// Files one report.
    async fn file_report(&self) -> bool {
        true
    }
}

schema_roots! {
    backend: "sqlite",
    entities: [HostSurfaceFolder, HostSurfaceItem],
    described_query_types: [HostReports],
    described_mutation_types: [HostReportWrites],
}

/// Item secrets are readable only with the exact `secret.read` scope,
/// whatever the scope matcher admits.
struct ExactSecrets;

impl FieldPolicy for ExactSecrets {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok((entity, field) != ("HostSurfaceItem", "secret")
                || ctx
                    .data_opt::<AuthSubject>()
                    .is_some_and(|subject| subject.has_scope("secret.read")))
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

async fn database(scope_matching: ScopeMatching) -> Database {
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    for sql in [
        "CREATE TABLE host_surface_folders (id TEXT PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE TABLE host_surface_items (id TEXT PRIMARY KEY, folder_id TEXT NOT NULL, label TEXT NOT NULL, secret TEXT NOT NULL, weight INTEGER NOT NULL)",
        "INSERT INTO host_surface_folders VALUES ('f1', 'one')",
        "INSERT INTO host_surface_items VALUES ('i1', 'f1', 'first', 's1', 3), ('i2', 'f1', 'second', 's2', 5)",
    ] {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }
    db.set_scope_matching(scope_matching);
    db.set_entity_policy(ScopeEntityPolicy::new(
        &["org.surface.read"],
        &["org.surface.write"],
    ));
    db.set_field_policy(ExactSecrets);
    db
}

fn subject(scopes: &[&str]) -> AuthSubject {
    AuthSubject::builder("caller")
        .scopes(scopes.iter().map(|scope| (*scope).to_owned()).collect())
        .build()
}

async fn run(schema: &AppSchema, query: &str, scopes: &[&str]) -> Response {
    schema
        .execute(Request::new(query).data(subject(scopes)))
        .await
}

fn code(response: &Response) -> Option<String> {
    let error = response.errors.first()?;
    match error.extensions.as_ref()?.get("code")? {
        async_graphql::Value::String(code) => Some(code.clone()),
        _ => None,
    }
}

fn data(response: Response) -> serde_json::Value {
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().unwrap()
}

fn hand_built(db: &Database) -> AppSchema {
    Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db.clone())
    .finish()
}

#[tokio::test]
async fn custom_operation_roots_follow_the_host_matcher() {
    let schema = schema_builder(database(ScopeMatching::host_custom(Hierarchy)).await).finish();
    for scopes in [&["org.read"][..], &["admin.all"], &["org.reports.read"]] {
        assert_eq!(
            data(run(&schema, "{ hostReport admittedReport }", scopes).await),
            serde_json::json!({"hostReport": "report", "admittedReport": "admitted"}),
            "{scopes:?}"
        );
    }
    for scopes in [&["org.write"][..], &["unrelated.read"], &[]] {
        let refused = run(&schema, "{ hostReport }", scopes).await;
        assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"), "{scopes:?}");
    }
    let anonymous = schema.execute(Request::new("{ hostReport }")).await;
    assert_eq!(code(&anonymous).as_deref(), Some("UNAUTHENTICATED"));

    assert_eq!(
        data(run(&schema, "mutation { fileReport }", &["org.write"]).await),
        serde_json::json!({"fileReport": true})
    );
    let refused = run(&schema, "mutation { fileReport }", &["org.read"]).await;
    assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"));

    // Control: an exact database does not widen the declared scope.
    let exact = schema_builder(database(ScopeMatching::exact()).await).finish();
    let refused = run(&exact, "{ hostReport }", &["org.read"]).await;
    assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"));
}

/// The documented boundary for custom roots on a schema built by hand:
/// without the database's matcher in the schema data, declared scopes fall
/// back to exact matching, and only `Database::admit_scope_matching` refuses.
#[tokio::test]
async fn hand_built_custom_roots_must_admit_the_database_scope_matching() {
    let db = database(ScopeMatching::host_custom(Hierarchy)).await;
    let schema = hand_built(&db);
    let exact_holder = &["org.reports.read"][..];

    assert_eq!(
        data(run(&schema, "{ hostReport }", exact_holder).await),
        serde_json::json!({"hostReport": "report"})
    );
    let refused = run(&schema, "{ hostReport }", &["org.read"]).await;
    assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"));

    let refused = run(&schema, "{ admittedReport }", exact_holder).await;
    assert_eq!(
        code(&refused).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );

    // With the database's value in the schema data, both roots agree.
    let served = Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db.clone())
    .data(db.scope_matching().clone())
    .finish();
    assert_eq!(
        data(run(&served, "{ hostReport admittedReport }", &["org.read"]).await),
        serde_json::json!({"hostReport": "report", "admittedReport": "admitted"})
    );
}

#[tokio::test]
async fn scope_templates_are_expanded_before_the_matcher_decides() {
    let query = "{ hostSurfaceItem(id: \"i1\") { id } }";
    let schema = schema_builder(database(ScopeMatching::host_custom(Hierarchy)).await).finish();
    // `org.surface.read` satisfies the entity policy; the template decides.
    for scopes in [
        &["org.items.i1.read", "org.surface.read"][..],
        &["org.items.read", "org.surface.read"],
        &["org.read"],
        &["admin.all"],
    ] {
        assert_eq!(
            data(run(&schema, query, scopes).await),
            serde_json::json!({"hostSurfaceItem": {"id": "i1"}}),
            "{scopes:?}"
        );
    }
    for scopes in [
        &["org.items.i2.read", "org.surface.read"][..],
        &["org.items.i1.write", "org.surface.read"],
        &["org.surface.read"],
    ] {
        let refused = run(&schema, query, scopes).await;
        assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"), "{scopes:?}");
    }

    let exact = schema_builder(database(ScopeMatching::exact()).await).finish();
    let refused = run(&exact, query, &["org.read"]).await;
    assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"));
    assert_eq!(
        data(run(&exact, query, &["org.items.i1.read", "org.surface.read"]).await),
        serde_json::json!({"hostSurfaceItem": {"id": "i1"}})
    );
}

#[tokio::test]
async fn pages_aggregates_and_relations_follow_the_host_matcher() {
    let db = database(ScopeMatching::host_custom(Hierarchy)).await;
    let schema = schema_builder(db.clone()).finish();
    let list = "{ hostSurfaceItems { edges { node { id } } } }";
    let keyset = "{ hostSurfaceItemsKeyset(page: {limit: 5}) { edges { node { id } } } }";
    let aggregate = "{ hostSurfaceItemsAggregate(groupBy: [], metrics: [{operator: MAX, field: weight}], groupLimit: 10) { metrics { value } } }";
    let relation = "{ hostSurfaceFolder(id: \"f1\") { id items { edges { node { id } } } } }";

    let ids = serde_json::json!({"edges": [{"node": {"id": "i1"}}, {"node": {"id": "i2"}}]});
    assert_eq!(
        data(run(&schema, list, &["org.read"]).await)["hostSurfaceItems"],
        ids
    );
    assert_eq!(
        data(run(&schema, keyset, &["admin.all"]).await)["hostSurfaceItemsKeyset"]["edges"],
        ids["edges"]
    );
    let metrics = data(run(&schema, aggregate, &["org.read"]).await);
    let maximum = &metrics["hostSurfaceItemsAggregate"][0]["metrics"][0]["value"];
    assert_eq!(
        maximum.to_string().trim_matches('"').parse::<f64>().ok(),
        Some(5.0),
        "{metrics}"
    );
    assert_eq!(
        data(run(&schema, relation, &["org.read"]).await)["hostSurfaceFolder"]["items"],
        ids
    );

    // The entity policy's scope goes through the matcher too: the item scope
    // alone does not cover `org.surface.read`.
    for query in [list, keyset, aggregate] {
        let refused = run(&schema, query, &["org.items.read"]).await;
        assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"), "{query}");
        let refused = run(&schema, query, &["unrelated.read"]).await;
        assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"), "{query}");
    }

    // A request served with another matcher is refused on every surface.
    let other = Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db.clone())
    .data(ScopeMatching::host_custom(Hierarchy))
    .finish();
    for query in [list, keyset, aggregate, relation] {
        let refused = run(&other, query, &["admin.all"]).await;
        assert_eq!(
            code(&refused).as_deref(),
            Some("AUTHORIZATION_MISCONFIGURED"),
            "{query}"
        );
    }
}

#[tokio::test]
async fn field_policies_refuse_whatever_the_matcher_admits() {
    let schema = schema_builder(database(ScopeMatching::host_custom(Hierarchy)).await).finish();
    for query in [
        "{ hostSurfaceItems { edges { node { secret } } } }",
        "{ hostSurfaceItem(id: \"i1\") { secret } }",
        "{ hostSurfaceFolder(id: \"f1\") { items { edges { node { secret } } } } }",
    ] {
        let refused = run(&schema, query, &["admin.all"]).await;
        assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"), "{query}");
        assert!(
            !serde_json::to_string(&refused).unwrap().contains("\"s1\""),
            "{refused:?}"
        );
        let served = data(run(&schema, query, &["admin.all", "secret.read"]).await);
        assert!(served.to_string().contains("\"s1\""), "{served}");
    }
}
