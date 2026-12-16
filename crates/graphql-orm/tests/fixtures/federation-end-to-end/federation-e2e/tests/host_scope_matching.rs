#![cfg(feature = "sqlite")]
//! Host scope matching through an authenticated router (#207).
//!
//! Two subgraphs install the same host scope matcher and describe their
//! scope requirements as subgraph-owned policy. The router keeps its default
//! exact scope matcher.
//!
//! - `routed` publishes its SDL through
//!   `federation_sdl_with_scope_matching`: the router still refuses an
//!   unauthenticated caller, and every authenticated caller reaches the
//!   subgraph, whose host matcher admits or refuses it.
//! - `unrouted` publishes the generated SDL unchanged: the router keeps
//!   enforcing its `@requiresScopes` exactly and refuses a caller only the
//!   host matcher admits before the subgraph is asked.
//!
//! The subgraphs read the caller's scopes from a forwarded test header that
//! mirrors the router's bearer principal; every scope and rule is test-local.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_graphql::SDLExportOptions;
use graphql_orm::graphql::auth::{ScopeMatchError, ScopeMatchRequest, ScopeMatcher, ScopeMatching};
use graphql_orm::graphql::federation::federation_sdl_with_scope_matching;
use graphql_orm::graphql::orm::{
    GRAPHQL_HOST_CUSTOM_SCOPE_MATCHING_DETAIL, GraphqlOperationCatalog, GraphqlScopeMatchingMode,
};
use graphql_orm::prelude::*;
use graphql_orm_router::{
    AuthenticatedPrincipal, AuthenticationError, AuthenticationProvider, RouterConfig,
    StaticSubgraph,
};
use graphql_orm_router_protocol::{
    AuthorizationRequirement, CapabilitySet, Fingerprint, OperationDescriptor,
    SubgraphDescriptorBuilder,
};
use serde_json::{Value, json};

const SCOPE_HEADER: &str = "x-caller-scopes";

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

mod routed {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "host_routed_records",
        plural = "HostRoutedRecords",
        default_sort = "id ASC"
    )]
    #[graphql_orm(
        operation_authorization(
            categories = ["single_read", "list", "subscription"],
            any_scopes = [["org.records.read"], ["org.records.write", "org.audit.read"]]
        ),
        operation_authorization(categories = ["create"], all_scopes = ["org.records.write"])
    )]
    pub struct HostRoutedRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        pub label: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [HostRoutedRecord],
    }
}

mod unrouted {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "host_unrouted_records",
        plural = "HostUnroutedRecords",
        default_sort = "id ASC"
    )]
    #[graphql_orm(operation_authorization(
        categories = ["single_read", "list", "subscription"],
        any_scopes = [["org.records.read"]]
    ))]
    pub struct HostUnroutedRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        pub label: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [HostUnroutedRecord],
    }
}

/// Bearer tokens and the scopes the router admits for each.
const CALLERS: [(&str, &[&str]); 4] = [
    ("org-reader", &["org.read"]),
    ("administrator", &["admin.all"]),
    ("exact-reader", &["org.records.read"]),
    ("outsider", &["unrelated.read"]),
];

#[derive(Debug)]
struct FixtureTokens;

impl AuthenticationProvider for FixtureTokens {
    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        let (_, scopes) = CALLERS
            .iter()
            .find(|(known, _)| *known == token)
            .ok_or_else(|| AuthenticationError::invalid_credential("unknown fixture token"))?;
        AuthenticatedPrincipal::new(token, scopes.iter().copied(), None)
    }
}

async fn database(table: &str) -> Database {
    let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("SQLite test pool");
    for sql in [
        format!("CREATE TABLE {table} (id TEXT PRIMARY KEY NOT NULL, label TEXT NOT NULL)"),
        format!("INSERT INTO {table} (id, label) VALUES ('r1', 'one')"),
    ] {
        graphql_orm::sqlx::query(&sql)
            .execute(&pool)
            .await
            .expect("seed");
    }
    let mut db = Database::new(pool);
    db.set_scope_matching(ScopeMatching::host_custom(Hierarchy));
    db.set_entity_policy(ScopeEntityPolicy::authenticated());
    db
}

fn descriptor_json(
    name: &str,
    address: SocketAddr,
    sdl: &str,
    operations: Vec<OperationDescriptor>,
) -> String {
    let mut builder = SubgraphDescriptorBuilder::new(
        format!("{name}-service"),
        name,
        format!("http://{address}/graphql"),
        format!("http://{address}/sdl"),
        Fingerprint::sha256(sdl),
    )
    .expect("descriptor identity is valid")
    .capabilities(CapabilitySet {
        authorization_metadata: true,
        schema_fingerprints: true,
        ..CapabilitySet::default()
    })
    .require_semantic("authorizationMetadata");
    for operation in operations {
        builder = builder.operation(operation);
    }
    serde_json::to_string(&builder.build().expect("descriptor validates"))
        .expect("descriptor serializes")
}

/// Serves `schema` with `sdl` and the host-matched descriptor of `catalog`,
/// counting the GraphQL requests that reach it.
async fn serve<Q, M, S>(
    name: &'static str,
    schema: async_graphql::Schema<Q, M, S>,
    sdl: String,
    catalog: &GraphqlOperationCatalog,
    requests: Arc<AtomicUsize>,
) -> SocketAddr
where
    Q: async_graphql::ObjectType + 'static,
    M: async_graphql::ObjectType + 'static,
    S: async_graphql::SubscriptionType + 'static,
{
    let operations = catalog
        .router_protocol_operations()
        .expect("the host-matched catalogue exports protocol operations");
    for operation in &operations {
        if matches!(
            operation.field_name.as_str(),
            "hostRoutedRecord" | "hostUnroutedRecord"
        ) {
            assert!(
                matches!(
                    &operation.authorization,
                    AuthorizationRequirement::SubgraphOnly { policy }
                        if policy.detail == GRAPHQL_HOST_CUSTOM_SCOPE_MATCHING_DETAIL
                ),
                "{operation:?}"
            );
        }
    }
    subgraph_http::serve_with_descriptor(
        sdl.clone(),
        |address| descriptor_json(name, address, &sdl, operations),
        move |request| {
            let schema = schema.clone();
            let requests = requests.clone();
            async move {
                requests.fetch_add(1, Ordering::SeqCst);
                let scopes = request
                    .header(SCOPE_HEADER)
                    .unwrap_or_default()
                    .split(' ')
                    .filter(|scope| !scope.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                let mut graphql: async_graphql::Request =
                    serde_json::from_str(&request.body).expect("a GraphQL request");
                if request.header(SCOPE_HEADER).is_some() {
                    graphql = graphql.data(AuthSubject::builder("caller").scopes(scopes).build());
                }
                serde_json::to_string(&schema.execute(graphql).await).expect("a JSON response")
            }
        },
    )
    .await
}

struct RunningRouter {
    address: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RunningRouter {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// An authenticated router with the default exact scope matcher. A running
/// router installs process-global tracing, so this binary starts one.
async fn start_router(subgraphs: [(&'static str, SocketAddr); 2]) -> RunningRouter {
    let address = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("reserve a router port");
    let (ready, ready_receiver) = std::sync::mpsc::channel();
    let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel();
    let thread = std::thread::spawn(move || {
        ntex::rt::System::build()
            .name("host-scope-matching-router")
            .build(ntex::rt::DefaultRuntime)
            .block_on(async move {
                let mut config = RouterConfig::new(address)
                    .with_authentication_provider(Arc::new(FixtureTokens))
                    .forward_header(SCOPE_HEADER);
                for (name, subgraph) in subgraphs {
                    config = config.with_subgraph(
                        StaticSubgraph::new(
                            name,
                            format!("http://{subgraph}/graphql"),
                            format!("http://{subgraph}/sdl"),
                        )
                        .with_protocol_url(format!("http://{subgraph}/descriptor")),
                    );
                }
                let prepared = match config.prepare().await {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                prepared
                    .run_until_shutdown(async move {
                        let _ = shutdown_signal.await;
                    })
                    .await
                    .expect("the router runs until it is asked to stop");
            });
    });
    let prepared = tokio::task::spawn_blocking(move || {
        ready_receiver
            .recv_timeout(Duration::from_secs(60))
            .expect("the router reports its preparation result")
    })
    .await
    .expect("join the router preparation wait");
    if let Err(error) = prepared {
        let _ = thread.join();
        panic!("the host-matched graph must prepare: {error}");
    }
    RunningRouter {
        address,
        shutdown: Some(shutdown),
        thread: Some(thread),
    }
}

async fn wait_until_ready(client: &reqwest::Client, address: SocketAddr) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = client
            .get(format!("http://{address}/readiness"))
            .send()
            .await
            && response.status().is_success()
        {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "router readiness");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn post(
    client: &reqwest::Client,
    router: &RunningRouter,
    token: Option<&str>,
    query: &str,
) -> Value {
    let mut request = client
        .post(format!("http://{}/graphql", router.address))
        .json(&json!({ "query": query }));
    if let Some(token) = token {
        let (_, scopes) = CALLERS
            .iter()
            .find(|(known, _)| *known == token)
            .expect("a fixture caller");
        request = request
            .bearer_auth(token)
            .header(SCOPE_HEADER, scopes.join(" "));
    }
    let body = request
        .send()
        .await
        .expect("the router answers")
        .text()
        .await
        .expect("a response body");
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("non-JSON body {error}: {body}"))
}

fn first_code(response: &Value) -> Option<&str> {
    response["errors"][0]["extensions"]["code"].as_str()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_matched_operations_are_decided_by_the_subgraph_behind_an_exact_router() {
    let routed_db = database("host_routed_records").await;
    let routed_catalog = routed::graphql_orm_operation_catalog()
        .clone()
        .with_scope_matching(routed_db.scope_matching_mode());
    assert_eq!(
        routed_catalog.scope_matching(),
        GraphqlScopeMatchingMode::HostCustom
    );
    let routed_schema = routed::schema_builder(routed_db)
        .enable_subscription_in_federation()
        .finish();
    let generated = routed_schema.sdl_with_options(SDLExportOptions::new().federation());
    assert!(generated.contains("org.records.read"), "{generated}");
    let routed_sdl = federation_sdl_with_scope_matching(&generated, &routed_catalog)
        .expect("the host-matched SDL exports");
    // Only the directive definitions remain; no root field keeps a scope.
    assert!(!routed_sdl.contains("org."), "{routed_sdl}");
    assert!(
        routed_sdl.contains("@federation__authenticated"),
        "{routed_sdl}"
    );
    let routed_requests = Arc::new(AtomicUsize::new(0));
    let routed_address = serve(
        "routed",
        routed_schema,
        routed_sdl,
        &routed_catalog,
        routed_requests.clone(),
    )
    .await;

    let unrouted_db = database("host_unrouted_records").await;
    let unrouted_catalog = unrouted::graphql_orm_operation_catalog()
        .clone()
        .with_scope_matching(unrouted_db.scope_matching_mode());
    let unrouted_schema = unrouted::schema_builder(unrouted_db)
        .enable_subscription_in_federation()
        .finish();
    // Published without the host-matched export.
    let unrouted_sdl = unrouted_schema.sdl_with_options(SDLExportOptions::new().federation());
    let unrouted_requests = Arc::new(AtomicUsize::new(0));
    let unrouted_address = serve(
        "unrouted",
        unrouted_schema,
        unrouted_sdl,
        &unrouted_catalog,
        unrouted_requests.clone(),
    )
    .await;

    let router = start_router([("routed", routed_address), ("unrouted", unrouted_address)]).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("HTTP client");
    wait_until_ready(&client, router.address).await;

    let read = "{ hostRoutedRecord(id: \"r1\") { id } }";
    let list = "{ hostRoutedRecords { edges { node { id } } } }";

    // No caller: refused at the router, before the subgraph.
    for query in [read, list] {
        let refused = post(&client, &router, None, query).await;
        assert_eq!(first_code(&refused), Some("UNAUTHENTICATED"), "{refused}");
    }
    assert_eq!(routed_requests.load(Ordering::SeqCst), 0);

    // Callers only the host matcher admits pass the exact router and are
    // served by the subgraph.
    for token in ["org-reader", "administrator", "exact-reader"] {
        let served = post(&client, &router, Some(token), read).await;
        assert_eq!(
            served,
            json!({"data": {"hostRoutedRecord": {"id": "r1"}}}),
            "{token}"
        );
        let served = post(&client, &router, Some(token), list).await;
        assert_eq!(
            served,
            json!({"data": {"hostRoutedRecords": {"edges": [{"node": {"id": "r1"}}]}}}),
            "{token}"
        );
    }
    assert_eq!(routed_requests.load(Ordering::SeqCst), 6);

    // A caller the host matcher refuses reaches the subgraph and is refused
    // there.
    let refused = post(&client, &router, Some("outsider"), read).await;
    assert!(
        refused["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty()),
        "{refused}"
    );
    assert!(!refused.to_string().contains("\"r1\""), "{refused}");
    assert_eq!(routed_requests.load(Ordering::SeqCst), 7);

    // Without the host-matched export, the router compares the generated
    // `@requiresScopes` exactly and refuses a caller only the host admits.
    let unrouted_read = "{ hostUnroutedRecord(id: \"r1\") { id } }";
    for token in ["org-reader", "administrator"] {
        let refused = post(&client, &router, Some(token), unrouted_read).await;
        assert_eq!(first_code(&refused), Some("FORBIDDEN"), "{refused}");
        assert_eq!(
            refused["errors"][0]["message"], "required scope is missing",
            "{refused}"
        );
    }
    assert_eq!(unrouted_requests.load(Ordering::SeqCst), 0);
    let served = post(&client, &router, Some("exact-reader"), unrouted_read).await;
    assert_eq!(
        served,
        json!({"data": {"hostUnroutedRecord": {"id": "r1"}}})
    );
    assert_eq!(unrouted_requests.load(Ordering::SeqCst), 1);
}
