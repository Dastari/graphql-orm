//! Private-internal loopback seam tests for `GraphStore` + Hive plugin hook
//! integration (`WireProofPlugin`).
//!
//! All public-API wire and byte-route integration tests live in
//! `tests/wire_integration/main.rs`.

use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hive_router::{
    PlanExecutionOutput, PluginRegistry, ntex,
    plugins::{
        hooks::{
            on_graphql_analysis::{
                OnGraphqlAnalysisHookPayload, OnGraphqlAnalysisHookResult, Selection,
            },
            on_graphql_params::{OnGraphQLParamsStartHookPayload, OnGraphQLParamsStartHookResult},
            on_graphql_parse::{OnGraphQLParseHookResult, OnGraphQLParseStartHookPayload},
            on_http_request::{OnHttpRequestHookFuture, OnHttpRequestHookPayload},
            on_plugin_init::{OnPluginInitPayload, OnPluginInitResult},
            on_query_plan::{OnQueryPlanStartHookPayload, OnQueryPlanStartHookResult},
        },
        plugin_trait::{
            CacheHint, EndHookPayload, FromGraphQLErrorsToResponse, RouterPlugin, StartHookPayload,
        },
    },
};
use serde_json::{Value, json};

use crate::{
    AuthenticatedPrincipal, AuthenticationError, AuthenticationProvider, SubscriptionConfig,
    cache_memory::CacheMemory,
    subscriptions::{
        INTERNAL_SUBSCRIPTION_CONNECTION_HEADER, InternalConnectionContinuity,
        InternalSubscriptionEndpoint,
    },
};

use super::{CandidateSubgraph, GraphStore};

const CHILD_ENV: &str = "GRAPHQL_ORM_ROUTER_PRIVATE_WIRE_CHILD";
const PRODUCTS_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_PRIVATE_WIRE_PRODUCTS_ENDPOINT";
const REVIEWS_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_PRIVATE_WIRE_REVIEWS_ENDPOINT";
/// Bytes that the operation caches of the child may hold.
const CACHE_BUDGET_ENV: &str = "GRAPHQL_ORM_ROUTER_PRIVATE_WIRE_CACHE_BUDGET";
/// An operation of this name panics while Hive plans it.
const PANICKING_OPERATION: &str = "Panicking";
/// The parse hook refuses an operation of this name, as the router's own hook
/// does when the graph changed after the gateway accepted the document.
const REFUSED_OPERATION: &str = "Refused";
/// The analysis hook refuses an operation of this name, as the router's own hook
/// does when the normalized operation exceeds the field limit.
const REFUSED_LATER_OPERATION: &str = "RefusedLater";
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

const PRODUCTS_V1: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
    type Query { product(id: ID!): Product }
    type Mutation { renameProduct(id: ID!, name: String!): Product }
    type Subscription { productChanged(id: ID!): Product! }
    type Product @key(fields: "id") { id: ID!, name: String! }
"#;

const PRODUCTS_V2: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
    type Query { product(id: ID!): Product, version: String! }
    type Mutation { renameProduct(id: ID!, name: String!): Product }
    type Subscription { productChanged(id: ID!): Product!, productChangedV2(id: ID!): Product! }
    type Product @key(fields: "id") { id: ID!, name: String! }
"#;

const REVIEWS: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key", "@external"])
    type Product @key(fields: "id") { id: ID! @external, reviews: [Review!]! }
    type Review { body: String! }
"#;

const CONFLICTING_REVIEWS: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
    type Query { review: String }
    type Product @key(fields: "id") { id: Int! }
"#;

#[test]
fn router_child_entrypoint() {
    if env::var_os(CHILD_ENV).is_none() {
        return;
    }
    ntex::rt::System::build()
        .name("graphql-orm-router-private-wire-child")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            hive_router::init_rustls_crypto_provider();
            run_wire_app().await;
        });
}

async fn run_wire_app() {
    use hive_router::{background_tasks, config::load_config, ntex::web};
    let config = load_config(env::var("ROUTER_CONFIG_FILE_PATH").ok())
        .unwrap()
        .into_static();
    let mut telemetry = hive_router::telemetry::Telemetry::init_global(config).unwrap();
    let internal = crate::subscriptions::InternalSubscriptionEndpoint::generate().unwrap();
    internal.continuity.install(&mut telemetry.context);
    let budget = env::var(CACHE_BUDGET_ENV).map(|budget| budget.parse().unwrap());
    let cache_memory = Arc::new(budget.map_or_else(|_| CacheMemory::default(), CacheMemory::new));
    let private = (internal.clone(), cache_memory.clone());
    assert!(PRIVATE.set(private).is_ok());
    let mut tasks = background_tasks::BackgroundTasksManager::new();
    let (state, schema) = hive_router::configure_app_from_config(
        config,
        telemetry.context.clone(),
        &mut tasks,
        PluginRegistry::new().register::<WireProofPlugin>(),
    )
    .await
    .unwrap();
    tasks.register_handle(cache_memory.clone().run(state.clone(), schema.clone()));
    let paths = hive_router::RouterPaths::new(
        config.graphql_path().to_owned(),
        Some(internal.path.clone()),
        None,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let bound = listener.local_addr().unwrap();
    println!("\nWIRE_BOUND public {bound}");
    let _ = io::stdout().flush();
    let gateway = crate::subscriptions::SubscriptionGateway::new(
        SubscriptionConfig::default(),
        Arc::new(PrivateWireAuthProvider),
        internal,
        bound,
        Arc::new(crate::metrics::RouterMetrics::default()),
        None,
        false,
        crate::document_limits::DocumentLimits::default(),
        None,
        crate::drain::Drain::default(),
    );
    let public_path = config.websocket_path().unwrap().to_owned();
    let app_state = hive_router::RouterAppState {
        shared: state,
        schema,
    };
    let cached_state = app_state.clone();
    web::HttpServer::with_config(
        async move || Ok::<_, io::Error>(app_state.clone()),
        async move |_: &hive_router::RouterAppState| {
            let app = web::App::<hive_router::RouterAppState>::new()
                .middleware(hive_router::pipeline::request_identifiers::RequestIdentifiersService)
                .middleware(hive_router::plugins::plugins_service::PluginService::new(
                    paths.clone(),
                    None,
                ))
                .configure(|routes| {
                    let gateway = gateway.clone();
                    routes.service(
                        web::resource(public_path.as_str())
                            .guard(web::guard::fn_guard(|head| {
                                head.headers()
                                    .get(hive_router::ntex::http::header::UPGRADE)
                                    .and_then(|value| value.to_str().ok())
                                    .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
                            }))
                            .route(web::get().to(move |request| {
                                crate::subscriptions::websocket_index(request, gateway.clone())
                            })),
                    );
                    hive_router::configure_ntex_app(routes, &paths, None);
                    let state = cached_state.clone();
                    let cache_memory = cache_memory.clone();
                    let cache_memory_for_panic = cache_memory.clone();
                    routes.route(
                        "/caches/panic-next-round",
                        web::post().to(move || {
                            cache_memory_for_panic.panic_next_round();
                            async move { web::HttpResponse::Ok().build() }
                        }),
                    );
                    routes.route(
                        "/caches",
                        web::get().to(move || {
                            let mut entries = [state.shared.parse_cache.iter().count(), 0, 0, 0];
                            state.schema.for_each_runtime(|runtime| {
                                entries[1] += runtime.validate_cache.iter().count();
                                entries[2] += runtime.normalize_cache.iter().count();
                                entries[3] += runtime.plan_cache.iter().count();
                            });
                            let latest = cache_memory.latest();
                            let report = json!({
                                "entries": entries,
                                "retained": latest.retained_bytes,
                                "removed": latest.removed_entries,
                                "rounds": latest.rounds,
                                "panics": latest.panics,
                                "parse_hits": PARSE_HITS.load(Ordering::Acquire),
                                "parse_misses": PARSE_MISSES.load(Ordering::Acquire),
                            });
                            async move { web::HttpResponse::Ok().json(&report) }
                        }),
                    );
                });
            ntex::service::apply(crate::containment::OutermostLayer, app)
        },
    )
    .workers(1)
    .listen(listener, crate::transport::listener_config("wire-proof"))
    .unwrap()
    .run()
    .await
    .unwrap();
}

#[derive(Debug)]
struct PrivateWireAuthProvider;

impl AuthenticationProvider for PrivateWireAuthProvider {
    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        if token == "product-events" {
            return AuthenticatedPrincipal::new(
                "test-subject",
                vec!["products.p1.events"],
                SystemTime::now().checked_add(Duration::from_secs(3_600)),
            );
        }
        Err(AuthenticationError::invalid_credential(
            "test token rejected",
        ))
    }
}

/// The private endpoint and the cache accounting that the plugin shares with
/// the app of this child process.
static PRIVATE: std::sync::OnceLock<(InternalSubscriptionEndpoint, Arc<CacheMemory>)> =
    std::sync::OnceLock::new();
static PARSE_HITS: AtomicUsize = AtomicUsize::new(0);
static PARSE_MISSES: AtomicUsize = AtomicUsize::new(0);

struct WireProofPlugin {
    store: GraphStore,
}

impl WireProofPlugin {
    fn inputs(products: &str, reviews: &str) -> Result<Vec<CandidateSubgraph>, io::Error> {
        let products_endpoint = env::var(PRODUCTS_ENDPOINT_ENV).map_err(|error| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing {PRODUCTS_ENDPOINT_ENV}: {error}"),
            )
        })?;
        let reviews_endpoint = env::var(REVIEWS_ENDPOINT_ENV).map_err(|error| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing {REVIEWS_ENDPOINT_ENV}: {error}"),
            )
        })?;
        Ok(vec![
            CandidateSubgraph::new("products", &products_endpoint, products),
            CandidateSubgraph::new("reviews", &reviews_endpoint, reviews),
        ])
    }

    fn replace(&self, products: &str, reviews: &str) {
        let Ok(inputs) = Self::inputs(products, reviews) else {
            return;
        };
        let _ = self.store.replace(&inputs);
    }
}

#[hive_router::async_trait]
impl RouterPlugin for WireProofPlugin {
    type Config = ();

    fn plugin_name() -> &'static str {
        "graphql-orm-router-wire-proof"
    }

    fn on_plugin_init(payload: OnPluginInitPayload<Self>) -> OnPluginInitResult<Self> {
        let inputs = match Self::inputs(PRODUCTS_V1, REVIEWS) {
            Ok(inputs) => inputs,
            Err(error) => return OnPluginInitPayload::<Self>::error(error),
        };
        match GraphStore::new(&inputs) {
            Ok(store) => payload.initialize_plugin(Self { store }),
            Err(error) => OnPluginInitPayload::<Self>::error(error),
        }
    }

    fn on_http_request<'request>(
        &'request self,
        payload: OnHttpRequestHookPayload<'request>,
    ) -> OnHttpRequestHookFuture<'request> {
        Box::pin(async move {
            match payload
                .router_http_request
                .headers()
                .get("x-graphql-orm-wire-switch")
                .and_then(|value| value.to_str().ok())
            {
                Some("v2") => self.replace(PRODUCTS_V2, REVIEWS),
                Some("invalid") => self.replace(PRODUCTS_V2, CONFLICTING_REVIEWS),
                _ => {}
            }
            payload.set_supergraph(self.store.load().hive.clone());
            let slot = payload
                .router_http_request
                .headers()
                .get(INTERNAL_SUBSCRIPTION_CONNECTION_HEADER)
                .and_then(|token| PRIVATE.get()?.0.take_connection(token.to_str().ok()?));
            if let Some(slot) = slot {
                payload.context.insert(slot);
            }
            payload.proceed()
        })
    }

    async fn on_graphql_params<'execution>(
        &'execution self,
        payload: OnGraphQLParamsStartHookPayload<'execution>,
    ) -> OnGraphQLParamsStartHookResult<'execution> {
        let binding = payload
            .context
            .get_ref::<Arc<InternalConnectionContinuity>>()
            .and_then(|slot| slot.take());
        if let Some(binding) = binding {
            let life = hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
                .try_with(Arc::downgrade)
                .ok();
            binding.bind(life).await;
        }
        payload.proceed()
    }

    async fn on_graphql_parse<'execution>(
        &'execution self,
        payload: OnGraphQLParseStartHookPayload<'execution>,
    ) -> OnGraphQLParseHookResult<'execution> {
        let query = &payload.graphql_params.query;
        let operation_name = payload.graphql_params.operation_name.clone();
        payload.on_end(move |payload| {
            if matches!(payload.cache_hint, CacheHint::Miss) {
                PARSE_MISSES.fetch_add(1, Ordering::AcqRel);
                let cache_memory = &PRIVATE.get().unwrap().1;
                cache_memory.document_parsed(query, &payload.document);
            } else {
                PARSE_HITS.fetch_add(1, Ordering::AcqRel);
            }
            if operation_name.as_deref() == Some(REFUSED_OPERATION) {
                let refused = crate::document_limits::DocumentRefusal::Fields;
                return payload.end_with_graphql_error(
                    hive_router::GraphQLError::from_message_and_code(
                        refused.message(),
                        refused.code(),
                    ),
                    hive_router::http::StatusCode::BAD_REQUEST,
                );
            }
            payload.proceed()
        })
    }

    async fn on_query_plan<'execution>(
        &'execution self,
        payload: OnQueryPlanStartHookPayload<'execution>,
    ) -> OnQueryPlanStartHookResult<'execution> {
        let name = payload.filtered_operation_for_plan.name.as_deref();
        assert_ne!(name, Some(PANICKING_OPERATION), "synthetic failure");
        payload.proceed()
    }

    async fn on_graphql_analysis<'execution>(
        &'execution self,
        payload: &mut OnGraphqlAnalysisHookPayload<'execution>,
    ) -> OnGraphqlAnalysisHookResult {
        let name = payload.client_request_details.operation.name;
        if name == Some(REFUSED_LATER_OPERATION) {
            let refused = crate::document_limits::DocumentRefusal::Fields;
            return OnGraphqlAnalysisHookResult::EndWithResponse(
                PlanExecutionOutput::from_graphql_errors_to_response(
                    vec![hive_router::GraphQLError::from_message_and_code(
                        refused.message(),
                        refused.code(),
                    )],
                    hive_router::http::StatusCode::BAD_REQUEST,
                ),
            );
        }
        let deny_roots = payload
            .router_http_request
            .headers
            .get("x-graphql-orm-wire-deny")
            .and_then(|value| value.to_str().ok())
            == Some("root");
        if deny_roots {
            payload.filter_operation(|selection| match selection {
                Selection::Field(field)
                    if matches!(
                        field.parent_type_name,
                        "Query" | "Mutation" | "Subscription"
                    ) =>
                {
                    selection.reject(hive_router::GraphQLError::from_message_and_code(
                        "loopback test policy denied root field",
                        "WIRE_DENIED",
                    ))
                }
                _ => selection.keep(),
            });
        }
        OnGraphqlAnalysisHookResult::Proceed
    }
}

#[test]
fn hive_http_app_preserves_federation_and_replacement_invariants() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();

    let cross_subgraph = router.graphql(
        json!({"query": "query { product(id: \"p1\") { id name reviews { body } } }"}),
        &[],
    );
    assert_eq!(
        cross_subgraph["data"]["product"]["reviews"][0]["body"],
        "excellent"
    );
    assert!(
        products.opens() > 0,
        "root product request reached products"
    );
    assert!(reviews.opens() > 0, "entity follow-up reached reviews");

    let mutation = router.graphql(
        json!({"query": "mutation { renameProduct(id: \"p1\", name: \"renamed\") { id name } }"}),
        &[],
    );
    assert_eq!(mutation["data"]["renameProduct"]["name"], "renamed");

    let excluded = router.graphql(
        json!({
            "query": "query Denied($enabled: Boolean!) { product(id: \"p1\") @include(if: $enabled) { id } }",
            "variables": {"enabled": false}
        }),
        &[("x-graphql-orm-wire-deny", "root")],
    );
    assert_eq!(excluded["data"], json!({}));

    let opens_before_denial = products.opens() + reviews.opens();
    let denied = router.graphql(
        json!({
            "query": "query Denied($enabled: Boolean!) { product(id: \"p1\") @include(if: $enabled) { id } }",
            "variables": {"enabled": true}
        }),
        &[("x-graphql-orm-wire-deny", "root")],
    );
    assert_eq!(denied["errors"][0]["extensions"]["code"], "WIRE_DENIED");
    assert_eq!(
        products.opens() + reviews.opens(),
        opens_before_denial,
        "denial must happen before a downstream connection opens"
    );

    let router_for_slow_request = router.clone();
    let slow_request = thread::spawn(move || {
        router_for_slow_request.graphql(
            json!({"query": "query { product(id: \"slow\") { id name } }"}),
            &[],
        )
    });
    products.wait_for_slow_request();

    let replacement = router.graphql(
        json!({"query": "query { version }"}),
        &[("x-graphql-orm-wire-switch", "v2")],
    );
    assert_eq!(replacement["data"]["version"], "v2");

    products.release_slow_request();
    let slow_result = slow_request
        .join()
        .expect("slow request thread should not panic");
    assert_eq!(slow_result["data"]["product"]["id"], "slow");

    let invalid_replacement = router.graphql(
        json!({"query": "query { version }"}),
        &[("x-graphql-orm-wire-switch", "invalid")],
    );
    assert_eq!(
        invalid_replacement["data"]["version"], "v2",
        "an invalid candidate must preserve the last known good graph"
    );

    router.stop();
}

#[test]
fn hive_websocket_subscription_retires_and_reconnects_on_graph_replacement() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();

    let mut first_connection = TestWebSocket::connect(router.address);
    first_connection.connection_init();
    first_connection.subscribe(
        "v1",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let first_event = first_connection.wait_for_operation_message("v1", "next");
    assert_eq!(
        first_event["payload"]["data"]["productChanged"]["name"], "v1",
        "the first subscription must receive a test-owned upstream SSE event"
    );

    let replacement = router.graphql(
        json!({"query": "query { version }"}),
        &[("x-graphql-orm-wire-switch", "v2")],
    );
    assert_eq!(replacement["data"]["version"], "v2");

    let reload = first_connection.wait_for_operation_message("v1", "error");
    assert_eq!(
        reload["payload"][0]["extensions"]["code"], "SUBSCRIPTION_SCHEMA_RELOAD",
        "a retained graph must terminate the operation with a reload error"
    );
    first_connection.assert_terminal_error_and_reuse("v1");

    first_connection.subscribe(
        "stale",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let stale = first_connection.wait_for_operation_message("stale", "error");
    assert_eq!(
        stale["payload"][0]["extensions"]["code"], "SERVICE_UNAVAILABLE",
        "a connection selected from a retired graph must not start new operations"
    );
    first_connection.close();

    let mut second_connection = TestWebSocket::connect(router.address);
    second_connection.connection_init();
    second_connection.subscribe(
        "v2",
        "subscription { productChangedV2(id: \"p1\") { id name } }",
    );
    let second_event = second_connection.wait_for_operation_message("v2", "next");
    assert_eq!(
        second_event["payload"]["data"]["productChangedV2"]["name"], "v2",
        "a reconnect must select the replacement graph and its new operation"
    );
    second_connection.complete("v2");
    second_connection.close();

    router.stop();
}

fn assert_internal_error(message: &Value) {
    let errors = if message["type"] == "error" {
        &message["payload"]
    } else {
        &message["errors"]
    };
    let expected = json!([{
        "message": "Internal server error",
        "extensions": {"code": "INTERNAL_SERVER_ERROR"}
    }]);
    assert_eq!(errors, &expected, "{message}");
}

#[test]
fn a_panicked_http_request_keeps_its_connection() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();

    let mut stream = TcpStream::connect(router.address).unwrap();
    stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    let mut send = |name: &str| {
        let query = format!("query {name} {{ product(id: \"p1\") {{ name }} }}");
        let body = json!({"query": query}).to_string();
        write!(
            stream,
            "POST /graphql HTTP/1.1\r\nHost: router\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let (head, mut body) = read_head_and_body(&mut stream).expect("the connection stays open");
        read_http_body(&mut stream, &head, &mut body).unwrap();
        (head, serde_json::from_slice::<Value>(&body).unwrap())
    };
    for _ in 0..2 {
        let (head, response) = send(PANICKING_OPERATION);
        assert!(head.starts_with("HTTP/1.1 500"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/json")
        );
        assert_internal_error(&response);
        let (head, response) = send("Working");
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert_eq!(response["data"]["product"]["name"], "desk");
    }
    router.stop();
}

#[test]
fn a_panicked_websocket_operation_keeps_its_connection() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();
    let panicking = format!("query {PANICKING_OPERATION} {{ product(id: \"p1\") {{ name }} }}");
    let panicking_subscription =
        format!("subscription {PANICKING_OPERATION} {{ productChanged(id: \"p1\") {{ id }} }}");
    let working = "query Working { product(id: \"p1\") { name } }";
    let subscription = "subscription Live { productChanged(id: \"p1\") { id } }";

    let mut socket = TestWebSocket::connect(router.address);
    socket.connection_init();
    // Alone on the connection.
    for id in ["a", "b"] {
        socket.subscribe(id, &panicking);
        assert_internal_error(&socket.wait_for_operation_message(id, "error"));
        socket.subscribe(id, working);
        let result = socket.wait_for_operation_message(id, "next");
        assert_eq!(result["payload"]["data"]["product"]["name"], "desk");
        socket.wait_for_operation_message(id, "complete");
    }
    socket.close();

    let mut socket = TestWebSocket::connect(router.address);
    socket.connection_init();
    // A subscription that fails this way must not tell the client to retry.
    socket.subscribe("failing", &panicking_subscription);
    assert_internal_error(&socket.wait_for_operation_message("failing", "error"));
    // Beside a running subscription, which the client can start again.
    socket.subscribe("live", subscription);
    socket.wait_for_operation_message("live", "next");
    socket.subscribe("c", &panicking);
    let mut answers = [socket.next_message(), socket.next_message()];
    answers.sort_by_key(|answer| answer["id"].to_string());
    assert_internal_error(&answers[0]);
    assert_eq!(answers[1]["id"], "live");
    assert_eq!(
        answers[1]["payload"][0]["extensions"]["code"],
        "SUBSCRIPTION_CONTINUITY_LOST"
    );
    socket.subscribe("live", subscription);
    socket.wait_for_operation_message("live", "next");
    // Cancelled before its failure shows.
    socket.subscribe("cancelled", &panicking);
    socket.complete("cancelled");
    socket.subscribe("d", working);
    loop {
        let message = socket.next_message();
        assert_ne!(message["type"], "connection_ack");
        if message["id"] == "d" {
            if message["type"] == "error" {
                // It was sent over the connection that failed.
                assert_internal_error(&message);
                socket.subscribe("d", working);
                continue;
            }
            break;
        }
    }
    router.stop();
}

/// Hive answers a refusal of the parse or analysis hook with `next` and `complete`, which
/// the gateway sends as one `error` message.
#[test]
fn a_document_refused_after_the_gateway_ends_with_an_error_message() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect(router.address);
    socket.connection_init();
    for name in [REFUSED_OPERATION, REFUSED_LATER_OPERATION] {
        let query = format!("query {name} {{ product(id: \"p1\") {{ name }} }}");
        socket.send_json(&json!({
            "id": "1",
            "type": "subscribe",
            "payload": {"query": query, "operationName": name}
        }));
        assert_eq!(
            socket.next_message(),
            json!({"id": "1", "type": "error", "payload": [{
                "message": "GraphQL operation exceeds the configured field limit",
                "extensions": {"code": "OPERATION_LIMIT_EXCEEDED"}
            }]}),
            "{name}"
        );
    }
    // The ID is free again, and no late `complete` ends its next operation.
    socket.subscribe("1", "query { product(id: \"p1\") { name } }");
    let result = socket.next_message();
    assert_eq!(result["payload"]["data"]["product"]["name"], "desk");
    assert_eq!(
        socket.next_message(),
        json!({"id": "1", "type": "complete"})
    );
    router.stop();
}

#[test]
fn a_panicked_websocket_operation_spares_operations_in_progress() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect(router.address);
    socket.connection_init();
    socket.subscribe("slow", "query { product(id: \"slow\") { name } }");
    products.wait_for_slow_request();
    socket.subscribe(
        "panicked",
        &format!("query {PANICKING_OPERATION} {{ product(id: \"p1\") {{ name }} }}"),
    );
    let answer = socket.next_message();
    assert_eq!(answer["id"], "panicked");
    assert_internal_error(&answer);
    products.release_slow_request();
    let result = socket.wait_for_operation_message("slow", "next");
    assert_eq!(result["payload"]["data"]["product"]["name"], "desk");
    socket.wait_for_operation_message("slow", "complete");
    socket.subscribe("panicked", "query { product(id: \"p1\") { name } }");
    socket.wait_for_operation_message("panicked", "complete");
    // Closing the connection still ends what runs on it.
    socket.subscribe("live", "subscription { productChanged(id: \"p1\") { id } }");
    products.wait_for_streams(1);
    drop(socket);
    products.wait_for_streams(0);
    router.stop();
}

#[test]
fn a_connection_whose_operations_keep_panicking_is_closed() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();
    let panicking = format!("query {PANICKING_OPERATION} {{ product(id: \"p1\") {{ name }} }}");

    let mut socket = TestWebSocket::connect(router.address);
    socket.connection_init();
    for _ in 0..3 {
        socket.subscribe("panicked", &panicking);
        assert_internal_error(&socket.wait_for_operation_message("panicked", "error"));
    }
    socket.subscribe("panicked", &panicking);
    assert_eq!(socket.wait_for_close(), 1011);

    let mut socket = TestWebSocket::connect(router.address);
    socket.connection_init();
    router.stop();
}

#[test]
fn a_closed_connection_leaves_no_transport_behind() {
    const ROUNDS: usize = 8;
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();
    let round = |subscribed: bool| {
        let mut socket = TestWebSocket::connect(router.address);
        socket.connection_init();
        if subscribed {
            socket.subscribe("live", "subscription { productChanged(id: \"p1\") { id } }");
            socket.wait_for_operation_message("live", "next");
        }
        socket.subscribe("slow", "query { product(id: \"slow\") { name } }");
        products.wait_for_slow_request();
        socket.subscribe(
            "panicked",
            &format!("query {PANICKING_OPERATION} {{ product(id: \"p1\") {{ name }} }}"),
        );
        assert_internal_error(&socket.wait_for_operation_message("panicked", "error"));
        products.release_slow_request();
        socket.wait_for_operation_message("slow", "complete");
        drop(socket);
    };
    round(true);
    let before = router.open_descriptors();
    for index in 0..ROUNDS {
        round(index % 2 == 0);
    }
    products.wait_for_streams(0);
    let deadline = Instant::now() + TEST_TIMEOUT;
    while router.open_descriptors() > before {
        assert!(
            Instant::now() < deadline,
            "{before} descriptors became {}",
            router.open_descriptors()
        );
        thread::sleep(Duration::from_millis(50));
    }
    router.stop();
}

#[test]
fn operation_caches_stay_within_their_memory_budget() {
    const BUDGET: usize = 2 * 1024 * 1024;
    const OPERATIONS: usize = 60;

    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let budget = BUDGET.to_string();
    let environment = [(CACHE_BUDGET_ENV, budget.as_str())];
    let mut router =
        TestRouter::spawn_with_env(&temp, products.endpoint(), reviews.endpoint(), &environment);
    router.wait_until_ready();
    let caches = || {
        let response = raw_http(router.address, "GET", "/caches", &[], &[]).unwrap();
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    let entries = |caches: &Value| {
        let entries = caches["entries"].as_array().unwrap().clone();
        entries
            .iter()
            .map(|count| count.as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    // Waits until the accounting has caught up with the requests.
    let settled = || {
        let mut previous = caches();
        loop {
            thread::sleep(Duration::from_millis(300));
            let current = caches();
            if current == previous {
                return current;
            }
            previous = current;
        }
    };

    // Small operations stay cached: the budget is the only limit that moved.
    for index in 0..OPERATIONS {
        router.graphql(
            json!({"query": format!("query Small{index} {{ product(id: \"p1\") {{ name }} }}")}),
            &[],
        );
    }
    let small = settled();
    assert_eq!(small["removed"], 0, "{small}");
    assert_eq!(entries(&small)[0], OPERATIONS as u64, "{small}");

    for index in 0..OPERATIONS {
        let fields = (0..500)
            .map(|field| format!("large{index}_{field}: name "))
            .collect::<String>();
        router.graphql(
            json!({"query": format!("query Large{index} {{ product(id: \"p1\") {{ {fields} }} }}")}),
            &[],
        );
    }
    let large = settled();
    let retained = large["retained"].as_u64().unwrap() as usize;
    assert!(retained > 0 && retained <= BUDGET, "{large}");
    assert!(
        large["removed"].as_u64().unwrap() > OPERATIONS as u64,
        "{large}"
    );
    for cached in [0, 2] {
        assert!(
            entries(&large)[cached] < entries(&small)[cached] + OPERATIONS as u64 / 2,
            "{large}"
        );
    }
    // Some plans had to go as well: 60 large ones do not fit by themselves.
    assert!(
        entries(&large)[3] < entries(&small)[3] + OPERATIONS as u64,
        "{large}"
    );
    // The small operations were worth keeping.
    assert!(entries(&large)[0] >= OPERATIONS as u64, "{large}");
    router.stop();
}

#[test]
fn parsed_documents_survive_a_contained_cache_accounting_panic() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let temp = TemporaryConfig::new();
    let mut router = TestRouter::spawn(&temp, products.endpoint(), reviews.endpoint());
    router.wait_until_ready();
    let caches = || {
        let response = raw_http(router.address, "GET", "/caches", &[], &[]).unwrap();
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    let wait_until = |predicate: &dyn Fn(&Value) -> bool, label: &str| {
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            let current = caches();
            if predicate(&current) {
                return current;
            }
            assert!(Instant::now() < deadline, "{label}: {current}");
            thread::sleep(Duration::from_millis(25));
        }
    };

    let kept = json!({"query": "query KeptAcrossPanic { product(id: \"p1\") { name } }"});
    router.graphql(kept.clone(), &[]);
    let after_first = wait_until(
        &|snapshot| snapshot["rounds"].as_u64().unwrap() >= 1,
        "first accounting round",
    );
    assert_eq!(after_first["parse_misses"].as_u64().unwrap(), 1);
    assert_eq!(after_first["entries"][0].as_u64().unwrap(), 1);

    // Arm a panic in the next accounting round and wait for it to be contained.
    let response = raw_http(router.address, "POST", "/caches/panic-next-round", &[], &[]).unwrap();
    assert_eq!(response.status, 200);
    let after_panic = wait_until(
        &|snapshot| snapshot["panics"].as_u64().unwrap() >= 1,
        "contained accounting panic",
    );
    let rounds_at_panic = after_panic["rounds"].as_u64().unwrap();

    // Trigger two healthy accounting rounds after the panic. If the panic
    // discarded known parsed-document sizes, two rounds are enough for the
    // kept document to be marked unreported and evicted from parse_cache.
    router.graphql(
        json!({"query": "query PostPanicOne { product(id: \"p1\") { id } }"}),
        &[],
    );
    let after_round_one = wait_until(
        &|snapshot| snapshot["rounds"].as_u64().unwrap() > rounds_at_panic,
        "first post-panic accounting round",
    );
    let rounds_after_one = after_round_one["rounds"].as_u64().unwrap();
    router.graphql(
        json!({"query": "query PostPanicTwo { product(id: \"p1\") { id name } }"}),
        &[],
    );
    let after_round_two = wait_until(
        &|snapshot| snapshot["rounds"].as_u64().unwrap() > rounds_after_one,
        "second post-panic accounting round",
    );

    assert_eq!(
        after_round_two["removed"].as_u64().unwrap(),
        0,
        "kept parsed document must not be evicted after a contained panic: {after_round_two}"
    );
    assert_eq!(
        after_round_two["entries"][0].as_u64().unwrap(),
        3,
        "all parsed documents must stay cached: {after_round_two}"
    );

    let misses_before = after_round_two["parse_misses"].as_u64().unwrap();
    router.graphql(kept, &[]);
    let after_reuse = caches();
    assert_eq!(
        after_reuse["parse_misses"].as_u64().unwrap(),
        misses_before,
        "parsed document must hit parse_cache without re-parsing: {after_reuse}"
    );
    router.stop();
}

#[derive(Clone)]
struct TestRouter {
    address: SocketAddr,
    child: Arc<Mutex<Option<Child>>>,
}

impl TestRouter {
    fn spawn(
        config: &TemporaryConfig,
        products_endpoint: String,
        reviews_endpoint: String,
    ) -> Self {
        Self::spawn_with_env(config, products_endpoint, reviews_endpoint, &[])
    }

    fn spawn_with_env(
        config: &TemporaryConfig,
        products_endpoint: String,
        reviews_endpoint: String,
        environment: &[(&str, &str)],
    ) -> Self {
        let mut child = Command::new(env::current_exe().expect("test executable path"))
            .envs(environment.iter().copied())
            .arg("--exact")
            .arg("federation::wire_tests::router_child_entrypoint")
            .arg("--nocapture")
            .env(CHILD_ENV, "wire")
            .env("ROUTER_CONFIG_FILE_PATH", config.path())
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("router child should start");
        let stdout = child.stdout.take().expect("child stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(bound) = line.strip_prefix("WIRE_BOUND ") {
                    let _ = sender.send(bound.to_owned());
                }
            }
        });
        let bound = receiver
            .recv_timeout(TEST_TIMEOUT)
            .expect("child must report its owned listener");
        let (kind, address) = bound.split_once(' ').expect("listener report");
        assert_eq!(kind, "public");
        let address = address.parse().expect("bound socket address");
        Self {
            address,
            child: Arc::new(Mutex::new(Some(child))),
        }
    }

    fn wait_until_ready(&self) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(response) = raw_http(self.address, "GET", "/readiness", &[], &[])
                && response.status == 200
            {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("private wire router did not become ready in time");
    }

    fn graphql(&self, payload: Value, headers: &[(&str, &str)]) -> Value {
        let body = serde_json::to_vec(&payload).expect("request JSON");
        let mut all_headers = vec![("content-type", "application/json")];
        all_headers.extend_from_slice(headers);
        let response = raw_http(self.address, "POST", "/graphql", &all_headers, &body)
            .expect("HTTP GraphQL request");
        assert_eq!(
            response.status, 200,
            "unexpected status: {:?}",
            response.head
        );
        serde_json::from_slice(&response.body).expect("response JSON")
    }

    fn open_descriptors(&self) -> usize {
        let child = self.child.lock().unwrap();
        let pid = child.as_ref().expect("running router child").id();
        fs::read_dir(format!("/proc/{pid}/fd")).unwrap().count()
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for TestRouter {
    fn drop(&mut self) {
        if Arc::strong_count(&self.child) == 1 {
            self.stop();
        }
    }
}

struct TemporaryConfig {
    directory: PathBuf,
    config: PathBuf,
}

impl TemporaryConfig {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let directory = env::temp_dir().join(format!(
            "graphql-orm-router-private-wire-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).expect("temporary router directory");
        let config = directory.join("router.yaml");
        fs::write(
            &config,
            "supergraph:\n  source: plugin\nhttp:\n  host: 127.0.0.1\n  port: 0\n  workers: 1\nsubscriptions:\n  enabled: true\nwebsocket:\n  enabled: true\n  path: /ws\nplugins:\n  graphql-orm-router-wire-proof: {}\n",
        )
        .expect("temporary router config");
        Self { directory, config }
    }

    fn path(&self) -> &PathBuf {
        &self.config
    }
}

impl Drop for TemporaryConfig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

struct TestWebSocket {
    stream: TcpStream,
}

impl TestWebSocket {
    fn connect(address: SocketAddr) -> Self {
        let mut stream =
            TcpStream::connect_timeout(&address, Duration::from_secs(2)).expect("WS connect");
        stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
        write!(
            stream,
            "GET /ws HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n\r\n"
        )
        .unwrap();
        let (head, body) = read_head_and_body(&mut stream).expect("WS upgrade");
        assert!(body.is_empty());
        assert!(head.starts_with("HTTP/1.1 101"), "upgrade failed: {head}");
        Self { stream }
    }

    fn send_json(&mut self, value: &Value) {
        let payload = serde_json::to_vec(value).unwrap();
        write_masked_frame(&mut self.stream, 0x1, &payload).unwrap();
    }

    fn connection_init(&mut self) {
        self.send_json(&json!({
            "type": "connection_init",
            "payload": {"authorization": "Bearer product-events"}
        }));
        assert_eq!(self.next_message()["type"], "connection_ack");
    }

    fn subscribe(&mut self, id: &str, query: &str) {
        self.send_json(&json!({
            "id": id,
            "type": "subscribe",
            "payload": {"query": query}
        }));
    }

    fn complete(&mut self, id: &str) {
        self.send_json(&json!({"id": id, "type": "complete"}));
    }

    fn close(&mut self) {
        let _ = write_masked_frame(&mut self.stream, 0x8, &1000_u16.to_be_bytes());
    }

    fn wait_for_close(&mut self) -> u16 {
        loop {
            let (opcode, payload) = read_unmasked_frame(&mut self.stream).expect("WS frame");
            if opcode == 0x8 {
                return u16::from_be_bytes([payload[0], payload[1]]);
            }
        }
    }

    fn next_message(&mut self) -> Value {
        loop {
            let (opcode, payload) = read_unmasked_frame(&mut self.stream).expect("WS frame");
            match opcode {
                0x1 => return serde_json::from_slice(&payload).expect("WS JSON"),
                0x9 => write_masked_frame(&mut self.stream, 0xA, &payload).unwrap(),
                0xA => continue,
                other => panic!("unexpected WS opcode {other}"),
            }
        }
    }

    fn wait_for_operation_message(&mut self, id: &str, kind: &str) -> Value {
        loop {
            let message = self.next_message();
            if message["id"] == id && message["type"] == kind {
                return message;
            }
        }
    }

    fn assert_terminal_error_and_reuse(&mut self, id: &str) {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        let unexpected = read_unmasked_frame(&mut self.stream);
        self.stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        assert!(
            unexpected.is_err(),
            "no frame should follow a terminal error for {id}: {unexpected:?}"
        );
    }
}

fn write_masked_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | opcode);
    match payload.len() {
        0..=125 => frame.push(0x80 | payload.len() as u8),
        126..=65_535 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    let mask = [0x12, 0x34, 0x56, 0x78];
    frame.extend_from_slice(&mask);
    for (index, byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[index % 4]);
    }
    stream.write_all(&frame)?;
    stream.flush()
}

fn read_unmasked_frame(stream: &mut TcpStream) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0_u8; 2];
    stream.read_exact(&mut header)?;
    let opcode = header[0] & 0x0F;
    let length = match header[1] & 0x7F {
        126 => {
            let mut ext = [0_u8; 2];
            stream.read_exact(&mut ext)?;
            u16::from_be_bytes(ext) as usize
        }
        127 => {
            let mut ext = [0_u8; 8];
            stream.read_exact(&mut ext)?;
            u64::from_be_bytes(ext) as usize
        }
        len => len as usize,
    };
    let mut payload = vec![0_u8; length];
    stream.read_exact(&mut payload)?;
    Ok((opcode, payload))
}

#[derive(Clone, Copy)]
enum SubgraphKind {
    Products,
    Reviews,
}

#[derive(Default)]
struct SlowGate {
    state: Mutex<(bool, bool)>,
    condvar: Condvar,
}

impl SlowGate {
    fn hold_until_released(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.0 = true;
        self.condvar.notify_all();
        while !guard.1 {
            guard = self.condvar.wait(guard).unwrap();
        }
        *guard = (false, false);
        self.condvar.notify_all();
    }

    fn wait_for_request(&self) {
        let mut guard = self.state.lock().unwrap();
        while !guard.0 {
            let (next, timeout) = self.condvar.wait_timeout(guard, TEST_TIMEOUT).unwrap();
            guard = next;
            assert!(!timeout.timed_out(), "slow request did not arrive in time");
        }
    }

    fn release(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.1 = true;
        self.condvar.notify_all();
        // The gate can be used again once the request has passed.
        while guard.0 {
            guard = self.condvar.wait(guard).unwrap();
        }
    }
}

struct LoopbackSubgraph {
    address: SocketAddr,
    opens: Arc<AtomicUsize>,
    streams: Arc<AtomicUsize>,
    slow_gate: Arc<SlowGate>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LoopbackSubgraph {
    fn start(kind: SubgraphKind) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let opens = Arc::new(AtomicUsize::new(0));
        let streams = Arc::new(AtomicUsize::new(0));
        let slow_gate = Arc::new(SlowGate::default());
        let stopping = Arc::new(AtomicBool::new(false));
        let t_opens = opens.clone();
        let t_streams = streams.clone();
        let t_slow = slow_gate.clone();
        let t_stop = stopping.clone();
        let thread = thread::spawn(move || {
            for incoming in listener.incoming() {
                if t_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = incoming else { continue };
                let opens = t_opens.clone();
                let streams = t_streams.clone();
                let slow = t_slow.clone();
                let stop = t_stop.clone();
                thread::spawn(move || handle_subgraph(stream, kind, opens, streams, slow, stop));
            }
        });
        Self {
            address,
            opens,
            streams,
            slow_gate,
            stopping,
            thread: Some(thread),
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}/graphql", self.address)
    }

    fn opens(&self) -> usize {
        self.opens.load(Ordering::Acquire)
    }

    /// Waits until this many subscription streams are open.
    fn wait_for_streams(&self, expected: usize) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        while self.streams.load(Ordering::Acquire) != expected {
            assert!(Instant::now() < deadline, "{expected} open streams");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_slow_request(&self) {
        self.slow_gate.wait_for_request();
    }

    fn release_slow_request(&self) {
        self.slow_gate.release();
    }
}

impl Drop for LoopbackSubgraph {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.slow_gate.release();
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_subgraph(
    mut stream: TcpStream,
    kind: SubgraphKind,
    opens: Arc<AtomicUsize>,
    streams: Arc<AtomicUsize>,
    slow_gate: Arc<SlowGate>,
    stopping: Arc<AtomicBool>,
) {
    opens.fetch_add(1, Ordering::AcqRel);
    let Ok((head, mut body)) = read_head_and_body(&mut stream) else {
        return;
    };
    if read_http_body(&mut stream, &head, &mut body).is_err() {
        return;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return;
    };
    let query = payload["query"].as_str().unwrap_or_default();
    if matches!(kind, SubgraphKind::Products) && query.contains("slow") {
        slow_gate.hold_until_released();
    }
    if matches!(kind, SubgraphKind::Products) && query.contains("subscription") {
        let (field, name) = if query.contains("productChangedV2") {
            ("productChangedV2", "v2")
        } else {
            ("productChanged", "v1")
        };
        let event = json!({"data": {field: {"id": "p1", "name": name}}});
        streams.fetch_add(1, Ordering::AcqRel);
        let _ = write_sse_subscription(stream, &event, &stopping);
        streams.fetch_sub(1, Ordering::AcqRel);
        return;
    }
    let response = match kind {
        SubgraphKind::Products if query.contains("renameProduct") => {
            json!({"data": {"renameProduct": {"id": "p1", "name": "renamed"}}})
        }
        SubgraphKind::Products if query.contains("version") => {
            json!({"data": {"version": "v2"}})
        }
        SubgraphKind::Products => {
            let id = if query.contains("slow") { "slow" } else { "p1" };
            json!({"data": {"product": {"id": id, "name": "desk"}}})
        }
        SubgraphKind::Reviews => {
            json!({"data": {"_entities": [{"reviews": [{"body": "excellent"}]}]}})
        }
    };
    let bytes = serde_json::to_vec(&response).unwrap();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(&bytes);
}

fn write_sse_subscription(
    mut stream: TcpStream,
    event: &Value,
    stopping: &AtomicBool,
) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n",
    )?;
    write!(
        stream,
        "event: next\ndata: {}\n\n",
        serde_json::to_string(event).unwrap()
    )?;
    stream.flush()?;
    while !stopping.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(25));
        if stream.write_all(b": heartbeat\n\n").is_err() {
            break;
        }
        let _ = stream.flush();
    }
    Ok(())
}

struct HttpResponse {
    status: u16,
    head: String,
    body: Vec<u8>,
}

fn raw_http(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(TEST_TIMEOUT))?;
    stream.set_write_timeout(Some(TEST_TIMEOUT))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    stream.write_all(body)?;
    stream.flush()?;
    let (head, mut response_body) = read_head_and_body(&mut stream)?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
    read_http_body(&mut stream, &head, &mut response_body)?;
    Ok(HttpResponse {
        status,
        head,
        body: response_body,
    })
}

fn read_head_and_body(stream: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..position]).into_owned();
            let body = buffer[position + 4..].to_vec();
            return Ok((head, body));
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before HTTP headers completed",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn read_http_body(stream: &mut TcpStream, head: &str, body: &mut Vec<u8>) -> io::Result<()> {
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                let length: usize = value.trim().parse().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid content-length")
                })?;
                while body.len() < length {
                    let mut chunk = [0_u8; 1024];
                    let read = stream.read(&mut chunk)?;
                    if read == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..read]);
                }
                body.truncate(length);
                return Ok(());
            }
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                let mut rest = Vec::new();
                let _ = stream.read_to_end(&mut rest);
                body.extend_from_slice(&rest);
                let mut decoded = Vec::new();
                let mut cursor = body.as_slice();
                while let Some(pos) = cursor.windows(2).position(|w| w == b"\r\n") {
                    let size_str = std::str::from_utf8(&cursor[..pos])
                        .unwrap_or("0")
                        .split(';')
                        .next()
                        .unwrap_or("0")
                        .trim();
                    let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
                    cursor = &cursor[pos + 2..];
                    if size == 0 {
                        break;
                    }
                    if cursor.len() < size + 2 {
                        break;
                    }
                    decoded.extend_from_slice(&cursor[..size]);
                    cursor = &cursor[size + 2..];
                }
                *body = decoded;
                return Ok(());
            }
        }
    }
    let _ = stream.read_to_end(body);
    Ok(())
}
