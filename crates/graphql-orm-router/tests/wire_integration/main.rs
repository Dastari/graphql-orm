//! Loopback HTTP regression coverage for the private Hive integration seam.
//!
//! The parent test runs the router in a separate test process. That is
//! intentional: Hive owns a process-wide async runtime and server lifecycle.
//! The child process only starts a router; this module's parent process owns
//! the disposable loopback subgraphs and all assertions.
//!
//! The same fixture also proves the public `graphql-transport-ws` endpoint:
//! a streaming upstream event reaches a client, a retained schema ends its
//! subscriptions on replacement, and a reconnect selects the new schema.

use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use graphql_orm_router_protocol::{
    AdvertisedEndpoint, ArgumentDescriptor, AuthorizationRequirement, CapabilitySet,
    DescriptorFingerprints, Fingerprint, GraphqlEndpoints, OperationDescriptor, ProtocolVersion,
    RootOperationType, SchemaAdvertisement, ScopeSet, ScopeTemplate, SubgraphDescriptor,
    SubgraphId, SubgraphIdentity, SubgraphName,
};
use hive_router::ntex;
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use url::Url;

use graphql_orm_router::{
    AdminConfig, AuthenticatedPrincipal, AuthenticationError, AuthenticationProvider,
    NetworkPolicy, RequestLimits, RouterConfig, RouterError, RouterErrorKind, RouterFileConfig,
    RouterTelemetryConfig, ScopeMatcher, StaticSubgraph, SubgraphErrorLogConfig,
    SubgraphErrorMasking, SubscriptionConfig, TrustedSubgraph,
};

mod byte_routes;
mod continuation;
mod deadlines;
mod early_answers;
mod engine_contract;
mod shutdown;

/// Wire-level protocol boundary for internal persisted subscription frames (64 KiB).
const INTERNAL_FRAME_BYTES: usize = 64 * 1024;
/// Wire-level private extension key reserved for subscription variable projection.
const INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION: &str = "graphqlOrmRouterVariables";
/// Wire-level private header reserved for internal WebSocket bridge continuity binding.
const INTERNAL_SUBSCRIPTION_CONNECTION_HEADER: &str = "x-graphql-orm-router-connection";

const CHILD_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_CHILD";
const PRODUCTS_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_PRODUCTS_ENDPOINT";
const REVIEWS_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_REVIEWS_ENDPOINT";
const PRODUCTS_SDL_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_PRODUCTS_SDL_ENDPOINT";
const REVIEWS_SDL_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_REVIEWS_SDL_ENDPOINT";
const PRODUCTS_PROTOCOL_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_PRODUCTS_PROTOCOL_ENDPOINT";
const REVIEWS_PROTOCOL_ENDPOINT_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_REVIEWS_PROTOCOL_ENDPOINT";
const PROMETHEUS_LISTENER_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_PROMETHEUS_LISTENER";
const OMIT_OPERATION_NAME_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_OMIT_OPERATION_NAME";
/// Enables the refusal outcome, with a six-field operation limit.
const REFUSAL_OUTCOME_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_REFUSAL_OUTCOME";
/// A file whose content `stale` makes the `role-events` credential's role
/// expansion unavailable, as a role-scope catalogue past its maximum staleness.
const AUTHORITY_CONTROL_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_AUTHORITY_CONTROL";
/// Each fresh `role-events` expansion stays valid this long.
const ROLE_AUTHORITY_LIFETIME: Duration = Duration::from_millis(300);
const SUBGRAPH_ERROR_SETTINGS_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_SUBGRAPH_ERROR_SETTINGS";
const WS_MAX_CLIENT_MESSAGE_BYTES_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_WS_MAX_CLIENT_MESSAGE_BYTES";
const WS_MAX_RESULT_BYTES_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_WS_MAX_RESULT_BYTES";
const WS_ENABLE_ADMIN_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_WS_ENABLE_ADMIN";
const WS_MAX_OPERATIONS_PER_CONNECTION_ENV: &str =
    "GRAPHQL_ORM_ROUTER_WIRE_WS_MAX_OPERATIONS_PER_CONNECTION";
const WS_IDLE_TIMEOUT_MS_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_WS_IDLE_TIMEOUT_MS";
const WS_BROADCAST_CAPACITY_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_WS_BROADCAST_CAPACITY";
const WS_SUBGRAPH_BUFFER_CAPACITY_ENV: &str = "GRAPHQL_ORM_ROUTER_WIRE_WS_SUBGRAPH_BUFFER_CAPACITY";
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

/// Products whose nested `name` requires a scope set, for nested directive
/// enforcement.
const PRODUCTS_NESTED_DIRECTIVES: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key", "@requiresScopes"])
    type Query { product(id: ID!): Product }
    type Mutation { renameProduct(id: ID!, name: String!): Product }
    type Subscription { productChanged(id: ID!): Product! }
    type Product @key(fields: "id") {
        id: ID!
        name: String! @requiresScopes(scopes: [["products.p1.read"], ["products.admin"]])
    }
"#;

/// Reviews whose joined `reviews` field requires authentication.
const REVIEWS_NESTED_DIRECTIVES: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key", "@external", "@authenticated"])
    type Product @key(fields: "id") { id: ID! @external, reviews: [Review!]! @authenticated }
    type Review { body: String! }
"#;

const CONFLICTING_REVIEWS: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
    type Query { review: String }
    type Product @key(fields: "id") { id: Int! }
"#;

/// The selected test child runs the configured Hive HTTP app. It is a
/// no-op in the ordinary test process so the parent test can select this one
/// with `current_exe` without recursively starting a router.
#[test]
fn router_child_entrypoint() {
    let Some(mode) = env::var_os(CHILD_ENV) else {
        return;
    };

    ntex::rt::System::build()
        .name("graphql-orm-router-wire-child")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            if mode == "byte-routes" {
                byte_routes::run_child().await;
                return;
            }
            if mode == "admin" {
                let public_listener = bind_public_child_listener();
                let public_address = public_listener.local_addr().unwrap();
                let (admin_address, _admin_reservation) = reserve_admin_port();
                let products_endpoint = env::var(PRODUCTS_ENDPOINT_ENV).unwrap();
                let products_sdl = env::var(PRODUCTS_SDL_ENDPOINT_ENV).unwrap();
                let products_protocol = env::var(PRODUCTS_PROTOCOL_ENDPOINT_ENV).unwrap();
                let reviews_endpoint = env::var(REVIEWS_ENDPOINT_ENV).unwrap();
                let reviews_sdl = env::var(REVIEWS_SDL_ENDPOINT_ENV).unwrap();
                let reviews_protocol = env::var(REVIEWS_PROTOCOL_ENDPOINT_ENV).unwrap();
                let mut network = NetworkPolicy::new()
                    .allow_host("127.0.0.1")
                    .allow_network("127.0.0.0/8".parse().unwrap())
                    .allow_loopback(true);
                for endpoint in [&reviews_endpoint, &reviews_sdl, &reviews_protocol] {
                    network = network.allow_port(
                        Url::parse(endpoint)
                            .unwrap()
                            .port_or_known_default()
                            .unwrap(),
                    );
                }
                let trusted = TrustedSubgraph::new(
                    "reviews-service",
                    "reviews-service",
                    "reviews",
                    reviews_protocol,
                    endpoint_origin(&reviews_endpoint),
                    endpoint_origin(&reviews_sdl),
                )
                .with_schema_header("authorization", "Bearer schema-secret");
                let config = RouterConfig::new(public_address)
                    .with_graphql_path("/api/graphql")
                    .with_authentication_provider(Arc::new(TestAuthenticationProvider))
                    .with_scope_matcher(Arc::new(TestHierarchicalScopeMatcher))
                    .with_request_limits(
                        RequestLimits::new()
                            .with_max_request_body_bytes(512)
                            .with_max_parser_tokens(80)
                            .with_max_depth(4)
                            .with_max_aliases(12)
                            .with_max_directives(2)
                            .with_max_fields(6),
                    )
                    .with_subgraph(
                        StaticSubgraph::new("products", products_endpoint, products_sdl)
                            .with_protocol_url(products_protocol)
                            .with_schema_header("authorization", "Bearer schema-secret"),
                    )
                    .with_admin(
                        // The fixed-token test provider has no audience concept.
                        AdminConfig::new(admin_address, network)
                            .with_authentication_provider(Arc::new(TestAuthenticationProvider))
                            .allow_unverified_audience_separation(true)
                            .trust_subgraph(trusted)
                            .with_max_request_body_bytes(256),
                    );
                let prepared = config
                    .prepare()
                    .await
                    .expect("administrative graph should prepare");
                report_bound_listener("public", public_address);
                report_bound_listener("admin", admin_address);
                prepared
                    .run_until_shutdown_with_listener(futures::future::pending(), public_listener)
                    .await
                    .expect("administrative router should run");
                return;
            }
            if matches!(
                mode.to_str(),
                Some(
                    "static"
                        | "polling"
                        | "graceful"
                        | "auth"
                        | "auth-subscriptions"
                        | "auth-subscriptions-polling"
                        | "auth-subscriptions-clock-past"
                        | "auth-subscriptions-clock-ahead"
                        | "auth-subscriptions-clock-error"
                        | "auth-subscriptions-graceful"
                )
            ) {
                let authenticated =
                    !matches!(mode.to_str(), Some("static" | "polling" | "graceful"));
                let subscriptions = matches!(
                    mode.to_str(),
                    Some(
                        "auth-subscriptions"
                            | "auth-subscriptions-polling"
                            | "auth-subscriptions-clock-past"
                            | "auth-subscriptions-clock-ahead"
                            | "auth-subscriptions-clock-error"
                            | "auth-subscriptions-graceful"
                    )
                );
                let polling = matches!(
                    mode.to_str(),
                    Some("polling" | "auth-subscriptions-polling")
                );
                let public_listener = if mode == "graceful" {
                    // Use a non-default loopback address on Linux to reduce
                    // overlap with parallel tests binding 127.0.0.1:0 (does not
                    // exclude concurrent users of this address or macOS fallback).
                    TcpListener::bind(std::net::SocketAddr::from(([127, 0, 1, 1], 0)))
                        .unwrap_or_else(|_| bind_public_child_listener())
                } else {
                    bind_public_child_listener()
                };
                let public_address = public_listener.local_addr().unwrap();
                let products = StaticSubgraph::new(
                    "products",
                    env::var(PRODUCTS_ENDPOINT_ENV).expect("products endpoint"),
                    env::var(PRODUCTS_SDL_ENDPOINT_ENV).expect("products SDL endpoint"),
                )
                .with_schema_header("authorization", "Bearer schema-secret");
                let reviews = StaticSubgraph::new(
                    "reviews",
                    env::var(REVIEWS_ENDPOINT_ENV).expect("reviews endpoint"),
                    env::var(REVIEWS_SDL_ENDPOINT_ENV).expect("reviews SDL endpoint"),
                )
                .with_schema_header("authorization", "Bearer schema-secret");
                let config = if let Ok(file) = env::var(deadlines::CONFIG) {
                    let mut config: Value = serde_json::from_str(&file).unwrap();
                    config["listener"] = json!(public_address);
                    RouterFileConfig::from_json(&config.to_string()).unwrap().into_router_config().unwrap()
                } else {
                    RouterConfig::new(public_address)
                };
                let config = config
                    .with_graphql_path("/api/graphql")
                    .forward_header("x-approved")
                    .with_subgraph(if authenticated {
                        products.with_protocol_url(
                            env::var(PRODUCTS_PROTOCOL_ENDPOINT_ENV)
                                .expect("products protocol endpoint"),
                        )
                    } else {
                        products
                    })
                    .with_subgraph(if authenticated {
                        reviews.with_protocol_url(
                            env::var(REVIEWS_PROTOCOL_ENDPOINT_ENV)
                                .expect("reviews protocol endpoint"),
                        )
                    } else {
                        reviews
                    });
                let mut config = if authenticated {
                    config
                        .with_authentication_provider(Arc::new(TestAuthenticationProvider))
                        .with_scope_matcher(Arc::new(TestHierarchicalScopeMatcher))
                } else {
                    config.allow_anonymous_development(true)
                };
                if let Ok(path) = env::var("PERSISTED_MANIFEST") {
                    config = if env::var("PERSISTED_STRICT").unwrap() == "true" {
                        config.with_persisted_allow_list(path)
                    } else {
                        config.with_persisted_ids_or_text(path)
                    };
                }
                let clock_seconds = match mode.to_str() {
                    Some("auth-subscriptions-clock-past") => Some(Some(1_600_000_000)),
                    Some("auth-subscriptions-clock-ahead") => Some(Some(4_102_444_800)),
                    Some("auth-subscriptions-clock-error") => Some(None),
                    _ => None,
                };
                if let Some(seconds) = clock_seconds {
                    config = config.with_authentication_provider(Arc::new(TestClockProvider {
                        now: seconds
                            .map(|seconds| UNIX_EPOCH + Duration::new(seconds, 123_456_789)),
                    }));
                }
                if subscriptions {
                    let mut sub_config = SubscriptionConfig::new()
                        .with_max_connections(2)
                        .with_max_pending_connections(2)
                        .with_max_operations_per_connection(2)
                        .with_broadcast_capacity(2)
                        .with_subgraph_buffer_capacity(2)
                        .with_connection_init_timeout(Duration::from_millis(1500));
                    if let Ok(limit) = env::var(WS_MAX_CLIENT_MESSAGE_BYTES_ENV) {
                        sub_config = sub_config.with_max_client_message_bytes(
                            limit.parse().expect("valid max_client_message_bytes"),
                        );
                    }
                    if let Ok(limit) = env::var(WS_MAX_RESULT_BYTES_ENV) {
                        sub_config = sub_config.with_max_result_bytes(
                            limit.parse().expect("valid max_result_bytes"),
                        );
                    }
                    if let Ok(limit) = env::var(WS_MAX_OPERATIONS_PER_CONNECTION_ENV) {
                        sub_config = sub_config.with_max_operations_per_connection(
                            limit.parse().expect("valid max_operations_per_connection"),
                        );
                    }
                    if let Ok(idle_ms) = env::var(WS_IDLE_TIMEOUT_MS_ENV) {
                        sub_config = sub_config.with_idle_timeout(Duration::from_millis(
                            idle_ms.parse().expect("valid idle_timeout_ms"),
                        ));
                    }
                    if let Ok(capacity) = env::var(WS_BROADCAST_CAPACITY_ENV) {
                        sub_config = sub_config.with_broadcast_capacity(
                            capacity.parse().expect("valid broadcast_capacity"),
                        );
                    }
                    if let Ok(capacity) = env::var(WS_SUBGRAPH_BUFFER_CAPACITY_ENV) {
                        sub_config = sub_config.with_subgraph_buffer_capacity(
                            capacity.parse().expect("valid subgraph_buffer_capacity"),
                        );
                    }
                    config = config.with_subscriptions(sub_config);
                }
                if polling {
                    config = config
                        .with_schema_poll_interval(Duration::from_millis(100))
                        .with_schema_refresh_attempts(1);
                }
                if env::var_os("PERSISTED_INTROSPECTION").is_some() {
                    config = config.with_introspection(true);
                }
                if env::var_os(REFUSAL_OUTCOME_ENV).is_some() {
                    config = config
                        .with_refusal_outcome(true)
                        .with_request_limits(RequestLimits::new().with_max_fields(6));
                }
                if let Ok(settings) = env::var(SUBGRAPH_ERROR_SETTINGS_ENV) {
                    // Validate the file-config JSON shape through
                    // `RouterFileConfig::from_json().into_router_config()`.
                    // Because `RouterConfig`'s `subgraph_error_masking` and
                    // `subgraph_error_logging` fields are `pub(crate)`, this
                    // public-API wire harness mirrors those fields onto the
                    // fixture's `RouterConfig`; the end-to-end file-config
                    // mapping itself is verified by unit tests in
                    // `crates/graphql-orm-router/src/file_config.rs`.
                    let raw: Value = serde_json::from_str(&settings).unwrap();
                    let mut validation_doc = raw.clone();
                    validation_doc["listener"] = json!(std::net::SocketAddr::from(([127, 0, 0, 1], 0)).to_string());
                    validation_doc["anonymousDevelopment"] = json!(true);
                    validation_doc["subgraphs"] = json!([{
                        "name": "products",
                        "graphqlUrl": env::var(PRODUCTS_ENDPOINT_ENV).unwrap(),
                        "sdlUrl": env::var(PRODUCTS_SDL_ENDPOINT_ENV).unwrap()
                    }]);
                    RouterFileConfig::from_json(&validation_doc.to_string())
                        .unwrap()
                        .into_router_config()
                        .unwrap();
                    if let Some(mode) = raw.get("maskSubgraphErrors").and_then(Value::as_str) {
                        let masking = match mode {
                            "all" => SubgraphErrorMasking::All,
                            "none" => SubgraphErrorMasking::None,
                            "allowlist-by-code" => {
                                let codes = raw
                                    .get("subgraphErrorCodeAllowlist")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .map(|value| value.as_str().unwrap().to_owned())
                                    .collect();
                                SubgraphErrorMasking::AllowlistByCode { codes }
                            }
                            other => panic!("unexpected maskSubgraphErrors mode: {other}"),
                        };
                        config = config.with_subgraph_error_masking(masking);
                    }
                    if let Some(logging) = raw.get("subgraphErrorLogging") {
                        let logging: SubgraphErrorLogConfig =
                            serde_json::from_value(logging.clone()).unwrap();
                        config = config.with_subgraph_error_logging(logging);
                    }
                }
                if let Ok(listener) = env::var(PROMETHEUS_LISTENER_ENV) {
                    config = config.with_telemetry(
                        RouterTelemetryConfig::new()
                            .with_prometheus_listener(
                                listener.parse().expect("Prometheus listener address"),
                                "/internal/metrics",
                            )
                            .omit_operation_name_from_metrics(
                                env::var_os(OMIT_OPERATION_NAME_ENV).is_some(),
                            ),
                    );
                }
                let admin_reserved = if env::var_os(WS_ENABLE_ADMIN_ENV).is_some() {
                    let (address, reservation) = reserve_admin_port();
                    config = config.with_admin(
                        AdminConfig::new(address, NetworkPolicy::new())
                            .with_authentication_provider(Arc::new(TestAuthenticationProvider))
                            .allow_unverified_audience_separation(true),
                    );
                    Some((address, reservation))
                } else {
                    None
                };
                let admin_address = admin_reserved.as_ref().map(|(address, _)| *address);
                // Fixture defaults apply when this override is unavailable.
                let control = env::var("PERSISTED_CONTROL").ok();
                if control.is_some() {
                    config = config.with_schema_poll_interval(Duration::from_secs(3600));
                }
                let prepared = config.prepare().await.expect("static graph should prepare");
                assert_eq!(prepared.active_graph().version(), 1);
                if let Some(control) = &control {
                    // The parent test assigns a dedicated per-child `TMPDIR`.
                    // Snapshot discovery relies on the private
                    // `graphql-orm-persisted-*` temp-directory prefix created
                    // by `persisted.rs`.
                    let snapshot_path = fs::read_dir(env::temp_dir())
                        .expect("read test TMPDIR")
                        .filter_map(Result::ok)
                        .map(|entry| entry.path())
                        .find(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.starts_with("graphql-orm-persisted-"))
                        })
                        .expect("persisted snapshot directory in test TMPDIR")
                        .join("manifest.json");
                    fs::write(
                        format!("{control}.snapshot"),
                        snapshot_path.to_str().expect("UTF-8 snapshot path"),
                    )
                    .unwrap();
                }
                report_bound_listener("public", public_address);
                if let Some(admin_address) = admin_address {
                    report_bound_listener("admin", admin_address);
                }
                if let Some(control) = control {
                    let handle = prepared.handle();
                    prepared
                        .run_until_shutdown_with_listener(
                            async move {
                                loop {
                                    if fs::remove_file(&control).is_ok() {
                                        let outcome = handle.refresh().await.unwrap();
                                        let status = handle.status().await;
                                        let result = serde_json::to_vec(&json!({"outcome": format!("{outcome:?}"), "error": status.last_persisted_documents_error().or_else(|| status.last_composition_error()), "snapshotError": status.last_persisted_documents_error(), "compositionError": status.last_composition_error(), "compositionFailures": handle.metrics().composition_failure_total(), "version": status.active_graph().version(), "observed": status.subgraphs().iter().map(|s| s.observed_fingerprint()).collect::<Vec<_>>()})).unwrap();
                                        // The parent treats the result file's existence as
                                        // completion, so publish it with an atomic rename:
                                        // `fs::write` creates the file before writing it.
                                        let staged = format!("{control}.result.partial");
                                        fs::write(&staged, result).unwrap();
                                        fs::rename(&staged, format!("{control}.result")).unwrap();
                                    }
                                    // Kept: the parent signals through a file, which has no
                                    // cross-process notification, so the child polls for it.
                                    hive_router::tokio::time::sleep(Duration::from_millis(20)).await;
                                }
                            },
                            public_listener,
                        )
                        .await
                        .unwrap();
                    return;
                }

                if mode == "graceful" || mode == "auth-subscriptions-graceful" {
                    // Shut down once the parent closes stdin, after its request.
                    let (closed, stdin_closed) = futures::channel::oneshot::channel::<()>();
                    std::thread::spawn(move || {
                        // EOF or a read error both mean the parent let go of stdin.
                        let _ = io::copy(&mut io::stdin(), &mut io::sink());
                        let _ = closed.send(());
                    });
                    prepared
                        .run_until_shutdown_with_listener(
                            async move {
                                // A dropped sender also means stdin is gone.
                                let _ = stdin_closed.await;
                            },
                            public_listener,
                        )
                        .await
                        .expect("static public router should shut down gracefully");
                } else {
                    prepared
                        .run_until_shutdown_with_listener(
                            futures::future::pending(),
                            public_listener,
                        )
                        .await
                        .expect("static public router should run");
                }
                return;
            }
            panic!("unexpected wire integration child mode: {mode:?}");
        });
}

fn bind_public_child_listener() -> TcpListener {
    TcpListener::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("owned public child listener")
}

/// Reserves an ephemeral loopback port for the router's administrative listener.
///
/// On Linux, holding a bound-but-not-listening `SO_REUSEADDR` socket prevents
/// parallel ephemeral `127.0.0.1:0` binds from taking the port while still
/// allowing `ntex::web::HttpServer::bind` (`SO_REUSEADDR`) to bind and listen.
/// On non-Linux targets (such as macOS, where an exact address/port reuse
/// requires `SO_REUSEPORT` on both sockets), bind and release a plain loopback
/// port before the router binds.
#[cfg(target_os = "linux")]
fn reserve_admin_port() -> (SocketAddr, Option<hive_router::tokio::net::TcpSocket>) {
    let socket = hive_router::tokio::net::TcpSocket::new_v4().expect("admin reservation socket");
    socket
        .set_reuseaddr(true)
        .expect("admin reservation SO_REUSEADDR");
    socket
        .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("owned admin reservation");
    let address = socket.local_addr().expect("admin reservation local addr");
    (address, Some(socket))
}

#[cfg(not(target_os = "linux"))]
fn reserve_admin_port() -> (SocketAddr, Option<hive_router::tokio::net::TcpSocket>) {
    let listener = TcpListener::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("ephemeral admin port");
    let address = listener.local_addr().expect("admin local addr");
    drop(listener);
    (address, None)
}

fn report_bound_listener(kind: &str, address: SocketAddr) {
    if env::var_os(CHILD_ENV).is_some() {
        // Leading newline guarantees `WIRE_BOUND` starts at column 0 even when
        // `libtest` (`RUST_TEST_THREADS=1`) prints `test ... ` without a newline.
        println!("\nWIRE_BOUND {kind} {address}");
        let _ = io::stdout().flush();
    }
}

#[derive(Debug)]
struct TestAuthenticationProvider;

/// The `role-events` catalogue as the parent test controls it. The file holds
/// either `fresh`/`stale`, or `key=value` lines: `state`, `generation`,
/// space-separated `scopes`, `lifetime_ms`, and optional controlled `clock_ms`.
struct TestAuthority {
    stale: bool,
    revoked: bool,
    key_revoked: bool,
    key_stale: bool,
    key_recovers_on_authentication: usize,
    generation: u64,
    key_generation: u64,
    scopes: Vec<String>,
    lifetime: Duration,
    clock_ms: Option<u64>,
}

impl TestAuthority {
    fn now(&self) -> Instant {
        static START: OnceLock<Instant> = OnceLock::new();
        match self.clock_ms {
            Some(ms) => *START.get_or_init(Instant::now) + Duration::from_millis(ms),
            None => Instant::now(),
        }
    }

    fn read() -> Self {
        let mut authority = Self {
            stale: false,
            revoked: false,
            key_revoked: false,
            key_stale: false,
            key_recovers_on_authentication: 0,
            generation: 1,
            key_generation: 1,
            scopes: vec![
                "products.p1.events".to_owned(),
                "products.failure.events".to_owned(),
            ],
            lifetime: ROLE_AUTHORITY_LIFETIME,
            clock_ms: None,
        };
        let content = env::var_os(AUTHORITY_CONTROL_ENV)
            // Use the default fixture authority while its control file is unavailable.
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default();
        for line in content.lines().map(str::trim) {
            match line.split_once('=') {
                Some(("state", state)) => {
                    authority.stale = state == "stale";
                    authority.revoked = state == "revoked";
                }
                None if !line.is_empty() => {
                    authority.stale = line == "stale";
                    authority.revoked = line == "revoked";
                }
                Some(("generation", value)) => authority.generation = value.parse().unwrap(),
                Some(("key_generation", value)) => {
                    authority.key_generation = value.parse().unwrap();
                }
                Some(("key_revoked", value)) => authority.key_revoked = value == "true",
                Some(("key_stale", value)) => authority.key_stale = value == "true",
                Some(("key_recovers_on_authentication", value)) => {
                    authority.key_recovers_on_authentication = value.parse().unwrap();
                }
                Some(("scopes", value)) => {
                    authority.scopes = value.split_whitespace().map(str::to_owned).collect();
                }
                Some(("clock_ms", value)) => authority.clock_ms = Some(value.parse().unwrap()),
                Some(("lifetime_ms", value)) => {
                    authority.lifetime = Duration::from_millis(value.parse().unwrap());
                }
                _ => {}
            }
        }
        authority
    }
}

// Publish complete snapshots: truncating the live file lets the child read
// default scopes/generation/deadlines in the middle of a catalogue update.
fn publish_authority(path: &std::path::Path, content: &str) {
    let pending = path.with_extension("pending");
    fs::write(&pending, content).unwrap();
    fs::rename(pending, path).unwrap();
}

fn wait_for_authority(control: &std::path::Path, generation: u64, clock_ms: u64) {
    let expected = format!("{generation}:{clock_ms}");
    wait_until("role authority re-expansion", || {
        fs::read_to_string(control.with_extension("observed"))
            .unwrap_or_default()
            .lines()
            .any(|line| line == expected)
    });
}

/// Authentications of the `product-events` bearer in this child process.
static PRODUCT_EVENT_AUTHENTICATIONS: AtomicUsize = AtomicUsize::new(0);

impl AuthenticationProvider for TestAuthenticationProvider {
    fn monotonic_now(&self) -> Instant {
        TestAuthority::read().now()
    }

    fn authority_generation(&self) -> Option<u64> {
        Some(TestAuthority::read().generation)
    }

    fn verification_generation(&self) -> Option<u64> {
        let authority = TestAuthority::read();
        // Until the configured authentication commits a key-set refresh, the
        // key set reports no generation, as a stale JWKS cache does.
        let recovering = PRODUCT_EVENT_AUTHENTICATIONS.load(Ordering::SeqCst)
            < authority.key_recovers_on_authentication;
        (!authority.key_stale && !recovering).then_some(authority.key_generation)
    }

    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        if token == "role-events" {
            let authority = TestAuthority::read();
            if authority.revoked {
                return Err(AuthenticationError::invalid_credential(
                    "signing key was revoked",
                ));
            }
            if authority.stale {
                return Err(AuthenticationError::unavailable(
                    "role-scope catalogue snapshot exceeded its maximum staleness",
                ));
            }
            let deadline = authority.now() + authority.lifetime;
            let principal = AuthenticatedPrincipal::new(
                "role-subject",
                authority.scopes,
                SystemTime::now().checked_add(Duration::from_secs(3_600)),
            )?
            .with_authority_valid_until(deadline)
            .with_authority_generation(authority.generation);
            if let Some(control) = env::var_os(AUTHORITY_CONTROL_ENV) {
                let mut observed = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(PathBuf::from(control).with_extension("observed"))
                    .unwrap();
                observed
                    .write_all(
                        format!(
                            "{}:{}\n",
                            authority.generation,
                            authority.clock_ms.unwrap_or(0)
                        )
                        .as_bytes(),
                    )
                    .unwrap();
            }
            return Ok(principal);
        }
        if token == "product-events" {
            // Models a key-set refresh committing while this bearer is being
            // verified: the count gates `verification_generation` above.
            PRODUCT_EVENT_AUTHENTICATIONS.fetch_add(1, Ordering::SeqCst);
            let authority = TestAuthority::read();
            if authority.key_revoked {
                return Err(AuthenticationError::invalid_credential(
                    "signing key rotated out of JWKS",
                ));
            }
            if authority.key_stale {
                return Err(AuthenticationError::unavailable("JWKS cache is stale"));
            }
        }
        assert_ne!(token, "panicking", "synthetic provider failure");
        let (subject, scopes) = match token {
            // Reads make the scope matcher panic; `p1` events do not need it.
            "panicking-scope" => ("test-subject", vec!["products.p1.events", "products.panic"]),
            "product-p1" => ("test-subject", vec!["products.p1.read"]),
            "product-admin" => ("test-subject", vec!["products.admin"]),
            // Accepted here to show that the router refuses it first.
            "op\u{e9}rator" => (
                "operator",
                vec!["products.admin", "products.p1.read", "router.status"],
            ),
            "product-writer" => ("test-subject", vec!["products.write"]),
            "product-prefix" => ("test-subject", vec!["products.*"]),
            "product-nested" => ("test-subject", vec!["products.p1.x.read"]),
            "product-events" | "product-events-refreshed" | "short-lived" => (
                "test-subject",
                vec!["products.p1.events", "products.failure.events"],
            ),
            "admin" => (
                "operator",
                vec![
                    "router.status",
                    "router.refresh",
                    "router.register",
                    "router.remove",
                    "router.metrics",
                ],
            ),
            "status" => ("operator", vec!["router.status"]),
            "reviews-register" => ("reviews-service", vec!["router.register"]),
            "wrong-register" => ("untrusted-service", vec!["router.register"]),
            _ => {
                return Err(AuthenticationError::invalid_credential(
                    "test token rejected",
                ));
            }
        };
        let lifetime = if token == "short-lived" { 1 } else { 3_600 };
        AuthenticatedPrincipal::new(
            subject,
            scopes,
            SystemTime::now().checked_add(Duration::from_secs(lifetime)),
        )
    }
}

// The real agql adapter's signed-token/clock mapping is tested in agql.rs.
// This wire provider isolates the gateway's handling of that same clock contract.
#[derive(Debug)]
struct TestClockProvider {
    now: Option<SystemTime>,
}
impl AuthenticationProvider for TestClockProvider {
    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        let principal = TestAuthenticationProvider.authenticate_bearer(token)?;
        AuthenticatedPrincipal::new(
            principal.subject(),
            principal.scopes().iter().cloned(),
            self.now
                .unwrap_or_else(SystemTime::now)
                .checked_add(Duration::from_secs(8)),
        )
    }

    fn current_time(&self) -> Result<SystemTime, AuthenticationError> {
        self.now
            .ok_or_else(|| AuthenticationError::unavailable("synthetic clock failure"))
    }
}

#[derive(Debug)]
struct TestHierarchicalScopeMatcher;

impl ScopeMatcher for TestHierarchicalScopeMatcher {
    fn matches(&self, granted: &str, required: &str) -> bool {
        assert_ne!(granted, "products.panic", "synthetic matcher failure");
        granted == required
            || granted
                .strip_suffix('*')
                .is_some_and(|prefix| required.starts_with(prefix))
    }
}

#[test]
fn static_children_bind_their_own_ports_even_when_the_old_choice_is_occupied() {
    let occupied = TcpListener::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let mut first = TestRouter::spawn_static(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
    );
    let mut second = TestRouter::spawn_static(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
    );
    first.wait_until_ready();
    second.wait_until_ready();
    assert_ne!(first.address, second.address);
    assert_ne!(first.address, occupied.local_addr().unwrap());
}

fn persisted_documents_wire_case(case: &str) {
    use sha2::{Digest, Sha256};
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let mut operations = authenticated_product_operations(false);
    operations[0].authorization = AuthorizationRequirement::AllScopes {
        scopes: vec![scope("products.{id}.read")],
    };
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        operations,
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let temp = TemporaryConfig::new();
    let manifest = temp.directory.join("manifest.json");
    let query = "query { __typename }";
    let mutation = "mutation { __typename }";
    let subscription = r#"subscription { productChanged(id: "p1") { id } }"#;
    let hash = |text: &str| format!("{:x}", Sha256::digest(text.as_bytes()));
    let protected = r#"query { product(id: "p1") { id } }"#;
    let introspection = "query { __schema { queryType { name } } }";
    let padded_subscription = format!(
        "{: <4096}",
        "subscription Events($Id: ID!) { productChanged(id: $Id) { id } }"
    );
    let padded_subscription = &padded_subscription[..];
    let large_query = "query Find($Id: ID!) { product(id: $Id) { id } }";
    let sized_document = |size: usize, padding: char| {
        format!(
            "{large_query}\n#{}",
            padding.to_string().repeat(size - large_query.len() - 2)
        )
    };
    let sized_documents = [
        ("20-kib", sized_document(20 * 1024, ' '), 0, true),
        (
            "20-kib-variables",
            sized_document(20 * 1024, ' '),
            33 * 1024,
            true,
        ),
        ("20-kib-escaped", sized_document(20 * 1024, '\t'), 0, true),
        ("36-kib", sized_document(36 * 1024, ' '), 0, true),
        (
            "36-kib-variables",
            sized_document(36 * 1024, ' '),
            33 * 1024,
            false,
        ),
        ("36-kib-escaped", sized_document(36 * 1024, '\t'), 0, false),
        ("70-kib", sized_document(70 * 1024, ' '), 0, false),
    ];
    let documents = [
        query,
        mutation,
        subscription,
        protected,
        introspection,
        padded_subscription,
    ]
    .into_iter()
    .chain(
        sized_documents
            .iter()
            .filter(|_| case == "document_sizes")
            .map(|(_, document, _, _)| document.as_str()),
    )
    .map(|text| (hash(text), text))
    .collect::<std::collections::BTreeMap<_, _>>();
    fs::write(&manifest, serde_json::to_vec(&documents).unwrap()).unwrap();
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env("TMPDIR", &temp.directory)
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint());
    if case != "disabled" {
        command.env("PERSISTED_MANIFEST", &manifest).env(
            "PERSISTED_STRICT",
            (!case.starts_with("non_strict")).to_string(),
        );
    }
    let control = temp.directory.join("refresh-control");
    if case.starts_with("snapshot_") {
        command.env("PERSISTED_CONTROL", &control);
    }
    if case.ends_with("authorization") {
        command.env("PERSISTED_INTROSPECTION", "true");
    }
    if case == "refusal_outcome" {
        command.env(REFUSAL_OUTCOME_ENV, "1");
    }
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut router = TestRouter::from_child(child, false).0;
    if case == "snapshot_cold_read" {
        // A TCP-only probe cannot invoke the Hive plugin or pin a runtime.
        wait_until("cold router TCP listener", || {
            TcpStream::connect_timeout(&router.address, Duration::from_millis(100)).is_ok()
        });
    } else {
        router.wait_until_ready();
    }
    let headers = [("authorization", "Bearer product-events")];
    let graphql =
        |status, payload| router.graphql_expecting("/api/graphql", payload, &headers, status);
    match case {
        "document_sizes" => {
            let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
            socket.connection_init_bearer("product-p1");
            for (label, document, unused_bytes, fits_websocket) in &sized_documents {
                let variables = json!({"Id": "p1", "Unused": "x".repeat(*unused_bytes)});
                let result = router.graphql_expecting(
                    "/api/graphql",
                    json!({"documentId": hash(document), "variables": variables}),
                    &[("authorization", "Bearer product-p1")],
                    200,
                );
                assert_eq!(result["data"]["product"]["id"], "p1", "{label}: {result}");
                let opens = products.opens();
                socket.send_json(&json!({"id": label, "type": "subscribe", "payload": {
                    "documentId": hash(document), "variables": variables
                }}));
                let result = socket.next_message();
                assert_eq!(result["id"], *label, "{result}");
                if *fits_websocket {
                    assert_eq!(result["type"], "next", "{label}: {result}");
                    // This scope requires the injected Id projection: a successful
                    // response proves it was preserved alongside the large document.
                    assert_eq!(
                        result["payload"]["data"]["product"]["id"], "p1",
                        "{label}: {result}"
                    );
                    let complete = socket.next_message();
                    assert_eq!(complete["type"], "complete", "{complete}");
                } else {
                    assert_eq!(result["type"], "error", "{label}: {result}");
                    assert_eq!(
                        result["payload"][0]["extensions"]["code"], "REQUEST_TOO_LARGE",
                        "{result}"
                    );
                    assert!(!result.to_string().contains("query Find"), "{result}");
                    assert_eq!(
                        products.opens(),
                        opens,
                        "oversized operation must not be forwarded"
                    );
                    // Reuse the same id immediately: the connection and operation
                    // tracking must remain usable, without a trailing complete.
                    socket.send_json(&json!({"id": label, "type": "subscribe", "payload": {"documentId": hash(query)}}));
                    let next = socket.next_message();
                    assert_eq!(next["type"], "next", "{next}");
                    assert_eq!(next["payload"]["data"]["__typename"], "Query", "{next}");
                    assert_eq!(socket.next_message()["type"], "complete");
                }
            }
            socket.close();
        }
        "ws_budget" => {
            let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
            socket.connection_init_bearer("product-events");
            socket.send_json(&json!({"id": "large", "type": "subscribe", "payload": {"documentId": hash(query), "variables": {"Unused": "x".repeat(33 * 1024)}}}));
            let result = socket.next_message();
            assert_eq!(result["type"], "next", "{result}");
            assert_eq!(result["payload"]["data"]["__typename"], "Query", "{result}");
            assert_eq!(socket.next_message()["type"], "complete");
            socket.send_json(&json!({"id": "still-open", "type": "subscribe", "payload": {"documentId": hash(padded_subscription), "variables": {"Id": "p1", "Unused": "x".repeat(28 * 1024)}}}));
            let result = socket.next_message();
            assert_eq!(
                result["payload"]["data"]["productChanged"]["id"], "p1",
                "{result}"
            );
            socket.close();
        }
        "snapshot_cold_read" => {
            let snapshot = fs::read_to_string(format!("{}.snapshot", control.display())).unwrap();
            let original = fs::read(&snapshot).unwrap();
            let tampered = r#"mutation { renameProduct(id: "p1", name: "tampered") { id } }"#;
            fs::write(
                &snapshot,
                serde_json::to_vec(&json!({hash(query): tampered})).unwrap(),
            )
            .unwrap();
            let opens_before = products.opens();
            for _ in 0..3 {
                let result = router.graphql_expecting(
                    "/api/graphql",
                    json!({"documentId": hash(query)}),
                    &headers,
                    503,
                );
                assert_eq!(
                    result["errors"][0]["extensions"]["code"], "SERVICE_UNAVAILABLE",
                    "{result}"
                );
                assert!(result.get("data").is_none(), "{result}");
                assert_eq!(
                    products.opens(),
                    opens_before,
                    "no tampered document may execute"
                );
            }
            // A pre-build check failure does not poison the generation.
            fs::write(&snapshot, original).unwrap();
            let original = graphql(200, json!({"documentId": hash(query)}));
            assert_eq!(original["data"]["__typename"], "Query", "{original}");
        }
        "snapshot_retry" => {
            let snapshot = fs::read_to_string(format!("{}.snapshot", control.display())).unwrap();
            let original = fs::read(&snapshot).unwrap();
            fs::remove_file(&snapshot).unwrap();
            products_sdl.set(PRODUCTS_V2, "persisted-v2", 200);
            products_protocol.set(
                protocol_descriptor(
                    "products",
                    products.endpoint(),
                    products_sdl.endpoint(),
                    authenticated_product_operations(true),
                ),
                "persisted-policy-v2",
                200,
            );
            let mut rounds = Vec::new();
            for round in 0..2 {
                if round == 1 {
                    fs::write(&snapshot, &original).unwrap();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o600)).unwrap();
                    }
                }
                fs::write(&control, "refresh").unwrap();
                rounds.push(take_refresh_result(&control));
            }
            assert_eq!(rounds[0]["outcome"], "Rejected", "{:?}", rounds);
            assert_eq!(rounds[1]["outcome"], "Activated", "{:?}", rounds);
            assert_eq!(rounds[1]["version"], 2);
            assert!(rounds[0]["compositionError"].is_null(), "{:?}", rounds);
            assert_eq!(rounds[0]["compositionFailures"], 0);
            assert!(
                rounds[0]["snapshotError"]
                    .as_str()
                    .unwrap()
                    .contains("persisted documents snapshot")
            );
            assert!(rounds[1]["snapshotError"].is_null(), "{:?}", rounds);
            assert!(
                rounds[0]["observed"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(Value::is_null),
                "{:?}",
                rounds
            );
        }

        "snapshot_rewrite" | "snapshot_delete" => {
            let original = graphql(200, json!({"documentId": hash(query)}));
            assert_eq!(original["data"]["__typename"], "Query", "{original}");
            let snapshot = fs::read_to_string(format!("{}.snapshot", control.display())).unwrap();
            if case == "snapshot_rewrite" {
                fs::write(
                    &snapshot,
                    serde_json::to_vec(&json!({hash(query): mutation})).unwrap(),
                )
                .unwrap();
            } else {
                fs::remove_file(&snapshot).unwrap();
            }
            products_sdl.set(PRODUCTS_V2, "persisted-v2", 200);
            products_protocol.set(
                protocol_descriptor(
                    "products",
                    products.endpoint(),
                    products_sdl.endpoint(),
                    authenticated_product_operations(true),
                ),
                "persisted-policy-v2",
                200,
            );
            fs::write(&control, "refresh").unwrap();
            let result = take_refresh_result(&control);
            assert_eq!(result["outcome"], "Rejected", "{result}");
            assert!(
                result["error"]
                    .as_str()
                    .unwrap()
                    .contains("persisted documents snapshot"),
                "{result}"
            );
            let result = graphql(200, json!({"documentId": hash(query)}));
            assert_eq!(result["data"]["__typename"], "Query", "{result}");
            let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
            socket.connection_init_bearer("product-events");
            socket.send_json(&json!({"id": "original", "type": "subscribe", "payload": {"documentId": hash(query)}}));
            let result = socket.next_message();
            assert_eq!(result["payload"]["data"]["__typename"], "Query", "{result}");
            socket.close();
        }
        "introspection_disabled" | "non_strict_introspection_disabled" => {
            let result = graphql(403, json!({"documentId": hash(introspection)}));
            assert_eq!(
                result["errors"][0]["extensions"]["code"], "INTROSPECTION_DISABLED",
                "{result}"
            );
            if case.starts_with("non_strict") {
                let plain = graphql(403, json!({"query": introspection}));
                assert_eq!(
                    plain["errors"][0]["extensions"]["code"],
                    result["errors"][0]["extensions"]["code"]
                );
            }
        }
        "authorization" | "non_strict_authorization" => {
            for (text, expected, status, credentials) in [
                (protected, "UNAUTHENTICATED", 200, &[][..]),
                (protected, "FORBIDDEN", 200, &headers[..]),
                (introspection, "UNAUTHENTICATED", 401, &[][..]),
            ] {
                let opens = products.opens();
                let result = router.graphql_expecting(
                    "/api/graphql",
                    json!({"documentId": hash(text)}),
                    credentials,
                    status,
                );
                assert_eq!(
                    result["errors"][0]["extensions"]["code"], expected,
                    "{result}"
                );
                assert_eq!(
                    products.opens(),
                    opens,
                    "id denial must precede upstream execution"
                );
                if case == "authorization" {
                    let both = router.graphql_expecting(
                        "/api/graphql",
                        json!({"documentId": hash(text), "query": query}),
                        credentials,
                        status,
                    );
                    assert_eq!(both["errors"][0]["extensions"]["code"], expected, "{both}");
                    assert_eq!(
                        products.opens(),
                        opens,
                        "strict id-plus-text denial must precede upstream execution"
                    );
                }
                if case == "non_strict_authorization" {
                    let plain = router.graphql_expecting(
                        "/api/graphql",
                        json!({"query": text}),
                        credentials,
                        status,
                    );
                    assert_eq!(
                        plain["errors"][0]["extensions"]["code"],
                        result["errors"][0]["extensions"]["code"]
                    );
                    assert_eq!(
                        products.opens(),
                        opens,
                        "free-text denial must precede upstream execution"
                    );
                    let both = router.graphql_expecting(
                        "/api/graphql",
                        json!({"documentId": hash(text), "query": query}),
                        credentials,
                        200,
                    );
                    assert_eq!(both["data"]["__typename"], "Query", "{both}");
                }
            }
        }
        "non_strict_ws" => {
            for payload in [
                json!({"documentId": hash(query)}),
                json!({"query": query}),
                json!({"documentId": hash(mutation), "query": query}),
            ] {
                let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
                socket.connection_init_bearer("product-events");
                socket
                    .send_json(&json!({"id": "ordinary", "type": "subscribe", "payload": payload}));
                let result = socket.next_message();
                assert_eq!(result["payload"]["data"]["__typename"], "Query", "{result}");
                socket.close();
            }
        }
        "apollo_unknown" => {
            let result = graphql(
                200,
                json!({"query": query, "extensions": {"persistedQuery": {"version": 1, "sha256Hash": hash("unknown")}}}),
            );
            assert_eq!(
                result["errors"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_NOT_FOUND",
                "{result}"
            );
        }
        "get_extensions" => {
            let mut url = Url::parse("http://router/api/graphql").unwrap();
            url.query_pairs_mut().append_pair(
                "extensions",
                &json!({"persistedQuery": {"version": 1, "sha256Hash": hash(query)}}).to_string(),
            );
            let result = raw_http_within(
                router.address,
                "GET",
                &format!("{}?{}", url.path(), url.query().unwrap()),
                &headers,
                None,
                HTTP_STREAM_PROBE,
            )
            .unwrap();
            let result = expect_graphql_json(&result, 200, "persisted GET");
            assert_eq!(result["data"]["__typename"], "Query", "{result}");
        }
        "non_strict" | "disabled" => {
            let plain = graphql(200, json!({"query": query}));
            assert_eq!(plain["data"]["__typename"], "Query", "{plain}");
            let status = if case == "disabled" { 400 } else { 200 };
            let result = graphql(status, json!({"documentId": hash(query)}));
            if case == "disabled" {
                assert!(result.get("errors").is_some(), "{result}");
            } else {
                assert_eq!(result["data"]["__typename"], "Query", "{result}");
            }
        }
        "post" => {
            let plain = graphql(200, json!({"query": query}));
            assert_eq!(
                plain["errors"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_ID_REQUIRED",
                "{plain}"
            );
            for payload in [
                json!({"documentId": hash(query)}),
                json!({"extensions": {"persistedQuery": {"version": 1, "sha256Hash": hash(query)}}}),
            ] {
                let result = graphql(200, payload);
                assert_eq!(result["data"]["__typename"], "Query", "{result}");
            }
            let body = serde_json::to_vec(&json!({"documentId": hash(subscription)})).unwrap();
            for path in ["/api/graphql", "/api/graphql/x", "/api/graphql/sha256:abc"] {
                let result = raw_http_within(
                    router.address,
                    "POST",
                    path,
                    &headers,
                    Some(&body),
                    HTTP_STREAM_PROBE,
                )
                .unwrap();
                assert_http_subscription_refused(path, &result);
            }
            // Rewriting the operator file cannot change the prepared allow-list.
            fs::write(&manifest, b"{}").unwrap();
            let result = graphql(200, json!({"documentId": hash(query)}));
            assert_eq!(result["data"]["__typename"], "Query", "{result}");
        }
        "redaction" => {
            let result = graphql(200, json!({"documentId": query, "query": query}));
            assert_eq!(
                result["errors"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_NOT_FOUND",
                "{result}"
            );
            assert!(
                !result.to_string().contains(query),
                "persisted errors must not echo document text: {result}"
            );
        }
        "refusal_outcome" => {
            let opens = products.opens() + reviews.opens();
            for (status, payload, code) in [
                (
                    200,
                    json!({"documentId": hash("unknown")}),
                    "PERSISTED_DOCUMENT_NOT_FOUND",
                ),
                (
                    200,
                    json!({"query": protected}),
                    "PERSISTED_DOCUMENT_ID_REQUIRED",
                ),
                (
                    400,
                    json!([{"documentId": hash(query)}, {"query": query}]),
                    "PERSISTED_DOCUMENT_EXTRACTION_FAILED",
                ),
            ] {
                let result = graphql(status, payload);
                assert_eq!(result["errors"][0]["extensions"]["code"], code, "{result}");
                assert_refused(code, &result);
                assert_eq!(products.opens() + reviews.opens(), opens, "{code}");
            }
            let allowed = graphql(200, json!({"documentId": hash(query)}));
            assert_eq!(allowed["data"]["__typename"], "Query", "{allowed}");
            assert!(allowed.get("errors").is_none(), "{allowed}");
            let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
            socket.connection_init_bearer("product-events");
            let opens = products.opens() + reviews.opens();
            socket.subscribe("text", protected);
            let error = socket.wait_for_operation_message("text", "error");
            assert_eq!(
                error["payload"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_ID_REQUIRED",
                "{error}"
            );
            assert_eq!(error["payload"][0]["extensions"]["outcome"], "refused");
            socket.send_json(&json!({"id": "unknown", "type": "subscribe", "payload": {"documentId": hash("unknown")}}));
            let error = socket.wait_for_operation_message("unknown", "error");
            assert_eq!(
                error["payload"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_NOT_FOUND",
                "{error}"
            );
            assert_eq!(error["payload"][0]["extensions"]["outcome"], "refused");
            assert_eq!(products.opens() + reviews.opens(), opens);
            socket.close();
        }
        "unknown" => {
            let result = graphql(200, json!({"documentId": hash("unknown"), "query": query}));
            assert_eq!(
                result["errors"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_NOT_FOUND",
                "{result}"
            );
        }
        "both" => {
            let result = graphql(200, json!({"documentId": hash(query), "query": mutation}));
            assert_eq!(result["data"]["__typename"], "Query", "{result}");
        }
        "batch" => {
            let result = graphql(400, json!([{"documentId": hash(query)}, {"query": query}]));
            assert_eq!(
                result["errors"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_EXTRACTION_FAILED",
                "{result}"
            );
        }
        "get" => {
            let result = raw_http_within(
                router.address,
                "GET",
                "/api/graphql?query=query%20%7B%20__typename%20%7D",
                &headers,
                None,
                HTTP_STREAM_PROBE,
            )
            .unwrap();
            let result = expect_graphql_json(&result, 200, "free-text GET");
            assert_eq!(
                result["errors"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_ID_REQUIRED",
                "{result}"
            );
            let path = format!("/api/graphql?documentId={}", hash(query));
            let result = raw_http_within(
                router.address,
                "GET",
                &path,
                &headers,
                None,
                HTTP_STREAM_PROBE,
            )
            .unwrap();
            let result = expect_graphql_json(&result, 200, "persisted GET");
            assert_eq!(result["data"]["__typename"], "Query", "{result}");
        }
        "ws_query" | "ws_mutation" | "ws_subscription" => {
            let text = match case {
                "ws_query" => query,
                "ws_mutation" => mutation,
                _ => subscription,
            };
            let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
            socket.connection_init_bearer("product-events");
            socket.subscribe("denied", text);
            let error = socket.next_message();
            assert_eq!(error["type"], "error", "{error}");
            assert_eq!(
                error["payload"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_ID_REQUIRED",
                "{error}"
            );
            socket.send_json(&json!({"id": "unknown", "type": "subscribe", "payload": {"documentId": hash("unknown"), "query": text}}));
            let error = socket.next_message();
            assert_eq!(
                error["payload"][0]["extensions"]["code"], "PERSISTED_DOCUMENT_NOT_FOUND",
                "{error}"
            );
            socket.close();
            for payload in [
                json!({"documentId": hash(text), "query": "query { unregistered }"}),
                json!({"extensions": {"persistedQuery": {"version": 1, "sha256Hash": hash(text)}}}),
            ] {
                let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
                socket.connection_init_bearer("product-events");
                socket
                    .send_json(&json!({"id": "allowed", "type": "subscribe", "payload": payload}));
                let result = socket.next_message();
                assert_eq!(result["type"], "next", "{result}");
                assert!(result["payload"].get("data").is_some(), "{result}");
                socket.close();
            }
        }
        _ => unreachable!(),
    }
}

/// Waits for the router child's answer to one control-file refresh, then
/// consumes it so the next refresh can be awaited the same way.
///
/// The child publishes the file with an atomic rename, so its existence
/// means the JSON is complete.
fn take_refresh_result(control: &std::path::Path) -> Value {
    let path = format!("{}.result", control.display());
    wait_until("persisted refresh result", || {
        std::path::Path::new(&path).exists()
    });
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "persisted refresh result is not JSON ({error}): {:?}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

#[test]
fn persisted_review_introspection_disabled() {
    persisted_documents_wire_case("introspection_disabled");
}
#[test]
fn persisted_review_non_strict_introspection_disabled() {
    persisted_documents_wire_case("non_strict_introspection_disabled");
}

#[test]
fn persisted_review_snapshot_retry() {
    persisted_documents_wire_case("snapshot_retry");
}

#[test]
fn persisted_review_snapshot_cold_read() {
    persisted_documents_wire_case("snapshot_cold_read");
}

#[test]
fn persisted_review_document_sizes() {
    persisted_documents_wire_case("document_sizes");
}

#[test]
fn persisted_review_ws_budget() {
    persisted_documents_wire_case("ws_budget");
}

#[test]
fn persisted_review_snapshot_rewrite() {
    persisted_documents_wire_case("snapshot_rewrite");
}

#[test]
fn persisted_review_snapshot_delete() {
    persisted_documents_wire_case("snapshot_delete");
}

#[test]
fn persisted_review_authorization() {
    persisted_documents_wire_case("authorization");
}

#[test]
fn persisted_review_non_strict_authorization() {
    persisted_documents_wire_case("non_strict_authorization");
}

#[test]
fn persisted_review_non_strict_ws() {
    persisted_documents_wire_case("non_strict_ws");
}

#[test]
fn persisted_review_apollo_unknown() {
    persisted_documents_wire_case("apollo_unknown");
}

#[test]
fn persisted_review_get_extensions() {
    persisted_documents_wire_case("get_extensions");
}

#[test]
fn persisted_wire_redaction() {
    persisted_documents_wire_case("redaction");
}

#[test]
fn persisted_wire_non_strict() {
    persisted_documents_wire_case("non_strict");
}

#[test]
fn persisted_wire_disabled() {
    persisted_documents_wire_case("disabled");
}

#[test]
fn persisted_wire_post() {
    persisted_documents_wire_case("post");
}

#[test]
fn persisted_wire_refusal_outcome() {
    persisted_documents_wire_case("refusal_outcome");
}

#[test]
fn persisted_wire_unknown() {
    persisted_documents_wire_case("unknown");
}

#[test]
fn persisted_wire_both() {
    persisted_documents_wire_case("both");
}

#[test]
fn persisted_wire_batch() {
    persisted_documents_wire_case("batch");
}

#[test]
fn persisted_wire_get() {
    persisted_documents_wire_case("get");
}

#[test]
fn persisted_wire_ws_query() {
    persisted_documents_wire_case("ws_query");
}

#[test]
fn persisted_wire_ws_mutation() {
    persisted_documents_wire_case("ws_mutation");
}

#[test]
fn persisted_wire_ws_subscription() {
    persisted_documents_wire_case("ws_subscription");
}

fn with_subgraph_error_router(
    settings: Option<&str>,
    test: impl FnOnce(&TestRouter, &std::sync::mpsc::Receiver<Value>),
) {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(
        r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Query { items(filter: String): ItemConnection!, product(id: ID!): Product }
        type ItemConnection { total: Int! }
        type Product @key(fields: "id") { id: ID! }
    "#,
    );
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let env: Vec<_> = settings
        .map(|settings| (SUBGRAPH_ERROR_SETTINGS_ENV, settings))
        .into_iter()
        .collect();
    let (mut router, logs) = TestRouter::spawn_static_with_logs(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        &env,
    );
    router.wait_until_ready();
    test(&router, &logs);
    router.stop();
}

fn two_alias_response(router: &TestRouter, operation_name: &str, bad_filter: &str) -> HttpResponse {
    let body = serde_json::to_vec(&json!({
        "query": format!(
            r#"query {operation_name}($filter: String) {{ a: items(filter: $filter) {{ total }} b: items(filter: "{bad_filter}") {{ total }} }}"#,
        ),
        "operationName": operation_name,
        "variables": {"filter": "private-variable"}
    }))
    .unwrap();
    let response = raw_http(
        router.address,
        "POST",
        "/api/graphql",
        &[
            ("x-request-id", "test-request-id"),
            ("x-approved", "private-header"),
            ("x-debug-unmask", "true"),
        ],
        Some(&body),
    )
    .unwrap();
    assert_eq!(response.status, 200);
    response
}

fn original_items_error() -> String {
    format!("Invalid item filter {}", "é".repeat(300))
}

fn assert_subgraph_error_log(
    event: &Value,
    operation_name: &str,
    code: Option<&str>,
    message: &str,
) {
    assert_eq!(event["message"], "downstream GraphQL error");
    assert_eq!(event["graphql_request_id"], "test-request-id");
    assert_eq!(event["operation_name"], operation_name);
    assert_eq!(event["subgraph"], "products");
    assert_eq!(event["response_path"], r#"["b"]"#);
    assert_eq!(event["extensions.code"].as_str(), code);
    assert_eq!(event["subgraph_error_message"], message);
    let serialized = event.to_string();
    for private in [
        "private-variable",
        "private-header",
        "123456789",
        "private-extension",
    ] {
        assert!(!serialized.contains(private), "{event}");
    }
}

#[test]
fn subgraph_errors_two_alias_default() {
    with_subgraph_error_router(None, |router, logs| {
        let response = two_alias_response(router, "ListItems", "bad");
        assert_eq!(
            std::str::from_utf8(&response.body).unwrap(),
            r#"{"data":null,"errors":[{"message":"Unexpected error","path":["b"],"extensions":{"code":"INVALID_INPUT","service":"products"}}]}"#,
        );
        let event = logs
            .recv_timeout(TEST_TIMEOUT)
            .expect("downstream error event");
        let truncated: String = original_items_error().chars().take(256).collect();
        assert_subgraph_error_log(&event, "ListItems", Some("INVALID_INPUT"), &truncated);
        assert!(logs.try_recv().is_err());
    });
}

#[test]
fn subgraph_errors_unmask_messages_and_log_full_text() {
    with_subgraph_error_router(
        Some(r#"{"maskSubgraphErrors":"none","subgraphErrorLogging":{"message":"full"}}"#),
        |router, logs| {
            let name = "ListItems".repeat(20);
            let response = two_alias_response(router, &name, "internal");
            let response: Value = serde_json::from_slice(&response.body).unwrap();
            let message = original_items_error();
            assert_eq!(
                response,
                json!({
                    "data": null,
                    "errors": [{
                        "message": message,
                        "path": ["b"],
                        "extensions": {"code": "INTERNAL_ERROR"}
                    }]
                })
            );
            let event = logs.recv_timeout(TEST_TIMEOUT).unwrap();
            assert_subgraph_error_log(&event, &name[..128], Some("INTERNAL_ERROR"), &message);
        },
    );
}

#[test]
fn subgraph_errors_allowlist_matches_only_original_codes_and_redacts_logs() {
    with_subgraph_error_router(
        Some(
            r#"{
            "maskSubgraphErrors":"allowlist-by-code",
            "subgraphErrorCodeAllowlist":["INVALID_INPUT","FORBIDDEN","DOWNSTREAM_SERVICE_ERROR"],
            "subgraphErrorLogging":{"message":"redacted"}
        }"#,
        ),
        |router, logs| {
            let original = original_items_error();
            for (filter, code, shown) in [
                ("bad", Some("INVALID_INPUT"), original.as_str()),
                ("forbidden", Some("FORBIDDEN"), original.as_str()),
                ("internal", Some("INTERNAL_ERROR"), "Unexpected error"),
                ("lowercase", Some("invalid_input"), "Unexpected error"),
                ("no-code", None, "Unexpected error"),
            ] {
                let response = two_alias_response(router, "ListItems", filter);
                let response: Value = serde_json::from_slice(&response.body).unwrap();
                assert_eq!(
                    response,
                    json!({
                        "data": null,
                        "errors": [{
                            "message": shown,
                            "path": ["b"],
                            "extensions": {"code": code.unwrap_or("DOWNSTREAM_SERVICE_ERROR")}
                        }]
                    })
                );
                let event = logs.recv_timeout(TEST_TIMEOUT).unwrap();
                assert_subgraph_error_log(&event, "ListItems", code, "[redacted]");
            }
        },
    );
}

#[test]
fn subgraph_errors_report_drops_without_a_follow_up_request() {
    with_subgraph_error_router(
        Some(r#"{"subgraphErrorLogging":{"maxEventsPerSecond":1}}"#),
        |router, logs| {
            let response = two_alias_response(router, "ListItems", "burst");
            let response: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(response["errors"].as_array().unwrap().len(), 3);
            let first = logs.recv_timeout(TEST_TIMEOUT).unwrap();
            assert_eq!(first["message"], "downstream GraphQL error");
            let summary = logs.recv_timeout(TEST_TIMEOUT).unwrap();
            assert_eq!(
                summary["message"],
                "downstream GraphQL error logs rate limited"
            );
            assert_eq!(summary["dropped"], 2);
            assert!(logs.try_recv().is_err());
        },
    );
}

#[test]
fn public_static_router_serves_only_after_complete_preparation() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let mut router = TestRouter::spawn_static(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
    );
    router.wait_until_ready();

    assert_eq!(router.probe("/health"), 200);
    assert_eq!(router.probe("/readiness"), 200);
    assert_eq!(router.probe("/graphql"), 404);
    assert_eq!(products_sdl.fetches(), 1);
    assert_eq!(reviews_sdl.fetches(), 1);

    let one_subgraph = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id name } }"}),
        &[("x-approved", "yes"), ("x-blocked", "no")],
    );
    assert_eq!(one_subgraph["data"]["product"]["name"], "desk");
    assert!(products.saw_approved_header());
    assert!(!products.saw_blocked_header());

    let federated = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id reviews { body } } }"}),
        &[],
    );
    assert_eq!(
        federated["data"]["product"]["reviews"][0]["body"],
        "excellent"
    );

    let mutation = router.graphql_at(
        "/api/graphql",
        json!({"query": "mutation { renameProduct(id: \"p1\", name: \"renamed\") { id name } }"}),
        &[],
    );
    assert_eq!(mutation["data"]["renameProduct"]["name"], "renamed");

    let downstream_error = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"failure\") { id name } }"}),
        &[],
    );
    assert_eq!(downstream_error["errors"][0]["path"], json!(["product"]));
    assert_eq!(
        downstream_error["errors"][0]["extensions"]["code"],
        "SUBGRAPH_FAILURE"
    );

    // A subgraph error's `outcome` extension reaches the client unchanged
    // beside its code, and the router adds none when the subgraph sent none.
    for outcome in [
        None,
        Some("refused"),
        Some("failed"),
        Some("committed"),
        Some("unknown"),
    ] {
        let name = format!("outcome-{}", outcome.unwrap_or("none"));
        let response = router.graphql_at(
            "/api/graphql",
            json!({"query": format!("mutation {{ renameProduct(id: \"p1\", name: \"{name}\") {{ id }} }}")}),
            &[],
        );
        let error = &response["errors"][0];
        assert_eq!(
            error["extensions"]["code"], "CONFLICT",
            "{name}: {response}"
        );
        assert_eq!(
            error["path"],
            json!(["renameProduct"]),
            "{name}: {response}"
        );
        assert_eq!(
            error["extensions"].get("outcome").and_then(Value::as_str),
            outcome,
            "{name}: {response}"
        );
    }

    // Pinned engine defaults: no mutations over GET and no request batching.
    let get_mutation = raw_http(
        router.address,
        "GET",
        "/api/graphql?query=mutation%20%7B%20renameProduct(id%3A%20%22p1%22%2C%20name%3A%20%22x%22)%20%7B%20id%20%7D%20%7D",
        &[("accept", "application/json")],
        None,
    )
    .unwrap();
    let get_mutation_body = String::from_utf8_lossy(&get_mutation.body);
    assert!(
        get_mutation_body.contains("MUTATION_NOT_ALLOWED_OVER_HTTP_GET"),
        "{} {get_mutation_body}",
        get_mutation.status
    );
    let batch = serde_json::to_vec(&json!([
        {"query": "query { product(id: \"p1\") { id } }"},
        {"query": "query { product(id: \"p1\") { id } }"}
    ]))
    .unwrap();
    let batched = raw_http(router.address, "POST", "/api/graphql", &[], Some(&batch)).unwrap();
    let batched_body = String::from_utf8_lossy(&batched.body);
    assert!(
        batched.status >= 400 && !batched_body.contains("\"data\""),
        "{} {batched_body}",
        batched.status
    );

    // A request head that stalls is closed by the HTTP server's header read
    // deadline instead of holding the connection open.
    let mut slow = TcpStream::connect(router.address).unwrap();
    slow.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    slow.write_all(b"GET /health HTTP/1.1\r\nHost: router\r\n")
        .unwrap();
    let started = Instant::now();
    let mut stalled = Vec::new();
    // This fixture checks shutdown timing and bytes even if the peer resets.
    let _ = slow.read_to_end(&mut stalled);
    assert!(
        started.elapsed() < TEST_TIMEOUT,
        "a stalled request head must be closed by the server"
    );
    assert!(
        stalled.is_empty() || stalled.starts_with(b"HTTP/1.1 408"),
        "{}",
        String::from_utf8_lossy(&stalled)
    );

    router.stop();
}

#[test]
fn prometheus_exporter_binds_only_its_separate_scrape_address() {
    prometheus_exporter_case(
        &std::net::SocketAddr::from(([127, 0, 0, 2], 0)).to_string(),
        false,
    );
}

#[test]
fn prometheus_exporter_binds_ipv6_and_can_omit_operation_names() {
    prometheus_exporter_case("[::1]:0", true);
}

/// Reserves a port for the exporter on `bind`, and the same port on the public
/// loopback address, which the test owns until it finishes.
///
/// The exporter port is only chosen on its own address, so a parallel test's
/// listener can hold the same port number on `127.0.0.1` and answer HTTP there.
/// Holding that port on the public address keeps the "nothing serves the
/// exporter on the public address" assertion about the router alone.
/// Returns `None`, after logging why, when `bind` cannot be bound on this host.
fn reserve_exporter_address(bind: &str) -> Option<(SocketAddr, TcpListener)> {
    for _ in 0..64 {
        let reserved = match TcpListener::bind(bind) {
            Ok(reserved) => reserved,
            Err(error) => {
                eprintln!("skipping: cannot bind the exporter address {bind} here: {error}");
                return None;
            }
        };
        let address = reserved.local_addr().unwrap();
        if let Ok(guard) = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, address.port())) {
            // Hive binds the exporter itself, so release it first.
            drop(reserved);
            return Some((address, guard));
        }
    }
    panic!("no port is free on both {bind} and the public loopback address");
}

fn prometheus_exporter_case(bind: &str, omit_operation_name: bool) {
    // IPv6 loopback is optional on a host (containers and some CI runners
    // disable it); there is nothing to prove there. Hosts that have it still
    // run the full case.
    let Some((metrics, public_guard)) = reserve_exporter_address(bind) else {
        return;
    };
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    // The public listener binds 127.0.0.1; the exporter binds `bind`, which
    // `reserve_exporter_address` chose.
    let mut command = Command::new(env::current_exe().expect("test executable path"));
    if omit_operation_name {
        command.env(OMIT_OPERATION_NAME_ENV, "true");
    }
    let child = command
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "static")
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PROMETHEUS_LISTENER_ENV, metrics.to_string())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("metrics router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();
    assert_eq!(
        router.address.ip(),
        "127.0.0.1".parse::<std::net::IpAddr>().unwrap()
    );

    let literal = "metrics-literal-7f3a";
    let operation = "MetricsOperation5d2b";
    let response = router.graphql_at(
        "/api/graphql",
        json!({"query": format!("query {operation} {{ product(id: \"{literal}\") {{ id }} }}")}),
        &[("x-approved", "metrics-header-9c1e")],
    );
    assert!(response.get("data").is_some(), "{response}");

    let mut scrape = None;
    wait_until("Prometheus scrape", || {
        scrape = raw_http(metrics, "GET", "/internal/metrics", &[], None)
            // The exporter may still be starting during this bounded retry.
            .ok()
            .filter(|response| response.status == 200);
        scrape.is_some()
    });
    let scrape = scrape.unwrap();
    let body = String::from_utf8_lossy(&scrape.body);
    assert!(body.contains("# TYPE"), "{body}");
    for secret in [literal, "metrics-header-9c1e", "schema-secret"] {
        assert!(
            !body.contains(secret),
            "the exporter must not publish request or credential text: {secret}"
        );
    }
    assert_eq!(
        body.contains(operation),
        !omit_operation_name,
        "the operation-name attribute follows the opt-in filter: {body}"
    );
    assert!(body.contains("http_server_request_duration"), "{body}");

    // The exporter is not on the public IP address, and the public listener
    // does not serve the scrape path.
    // `public_guard` holds the exporter's port on the public address and only
    // accepts and drops connections, so any HTTP answer there would be the
    // router's, and an exporter bound to the wildcard address would not have
    // been able to bind at all.
    let public_ip_metrics = std::net::SocketAddr::new(router.address.ip(), metrics.port());
    assert_eq!(public_guard.local_addr().unwrap(), public_ip_metrics);
    let stop_guard = Arc::new(AtomicBool::new(false));
    let guard_thread = {
        let stop_guard = Arc::clone(&stop_guard);
        thread::spawn(move || {
            // Blocking accept; the connection below wakes it once `stop_guard` is set.
            while let Ok((connection, _)) = public_guard.accept() {
                drop(connection);
                if stop_guard.load(Ordering::SeqCst) {
                    return;
                }
            }
        })
    };
    let public_ip_scrape = raw_http(public_ip_metrics, "GET", "/internal/metrics", &[], None);
    stop_guard.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(public_ip_metrics);
    guard_thread.join().unwrap();
    assert!(
        public_ip_scrape.is_err(),
        "nothing serves the exporter on the public IP address at the exporter port"
    );
    assert_ne!(router.probe("/internal/metrics"), 200);
    router.stop();
}

#[test]
fn prepared_router_gracefully_drains_and_releases_its_listener() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let mut router = TestRouter::spawn_static_mode(
        "graceful",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
    );
    router.wait_until_ready();
    let response = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id name } }"}),
        &[],
    );
    assert_eq!(response["data"]["product"]["name"], "desk");
    let status = {
        let mut child = lock_child(&router.child);
        let child = child.as_mut().unwrap();
        // Closing stdin is the child's shutdown signal.
        drop(child.stdin.take());
        child.wait().expect("graceful child should exit")
    };
    assert!(status.success());
    lock_child(&router.child).take();
    // Confirm the listener address can be freshly bound again after the router
    // process exits, retrying briefly while the kernel finishes closing it.
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        if let Ok(rebound) = TcpListener::bind(router.address) {
            drop(rebound);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "router listener address {} remained bound after graceful shutdown",
            router.address
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn public_polling_router_atomically_reloads_and_preserves_executable_lkg() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let mut router = TestRouter::spawn_polling(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
    );
    router.wait_until_ready();

    wait_until("conditional schema poll", || {
        products_sdl.conditional_fetches() > 0 && reviews_sdl.conditional_fetches() > 0
    });

    let router_for_slow_request = router.clone();
    let slow_request = thread::spawn(move || {
        router_for_slow_request.graphql_at(
            "/api/graphql",
            json!({"query": "query { product(id: \"slow\") { id name } }"}),
            &[],
        )
    });
    products.wait_for_slow_request();

    products_sdl.set(PRODUCTS_V2, "products-v2", 200);
    let replacement = wait_for_graphql(|| {
        router.graphql_at("/api/graphql", json!({"query": "query { version }"}), &[])
    });
    assert_eq!(replacement["data"]["version"], "v2");

    products.release_slow_request();
    let slow_result = slow_request
        .join()
        .expect("slow request thread should not panic");
    assert_eq!(slow_result["data"]["product"]["id"], "slow");

    products_sdl.set(CONFLICTING_REVIEWS, "products-invalid", 200);
    // Every fetch counted after this read serves the incompatible SDL. The
    // poller is serial, so the second such fetch starts only after the round
    // that fetched the first has finished composing it.
    let before_rejection = products_sdl.fetches();
    wait_until("incompatible schema poll round", || {
        products_sdl.fetches() > before_rejection + 1
    });
    let retained_after_rejection =
        router.graphql_at("/api/graphql", json!({"query": "query { version }"}), &[]);
    assert_eq!(retained_after_rejection["data"]["version"], "v2");

    let before_outage = products_sdl.fetches();
    products_sdl.set(PRODUCTS_V2, "products-unavailable", 503);
    wait_until("unavailable schema poll", || {
        products_sdl.fetches() > before_outage
    });
    let retained_during_outage =
        router.graphql_at("/api/graphql", json!({"query": "query { version }"}), &[]);
    assert_eq!(retained_during_outage["data"]["version"], "v2");

    products_sdl.set(PRODUCTS_V2, "products-recovered", 200);
    wait_until("schema recovery and new conditional ETag", || {
        products_sdl.conditional_fetches() >= 2
    });
    let recovered = router.graphql_at("/api/graphql", json!({"query": "query { version }"}), &[]);
    assert_eq!(recovered["data"]["version"], "v2");

    router.stop();
}

#[test]
fn authenticated_admin_registration_binds_identity_destinations_and_restart_state() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let (mut router, admin_address) = TestRouter::spawn_admin(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();

    let before = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id reviews { body } } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert!(before["errors"].is_array());

    assert_eq!(
        raw_http(admin_address, "GET", "/_router/status", &[], None)
            .unwrap()
            .status,
        401
    );
    assert_eq!(
        raw_http(
            admin_address,
            "GET",
            "/_router/status",
            &[("authorization", "Bearer reviews-register")],
            None,
        )
        .unwrap()
        .status,
        403
    );

    let registration = serde_json::to_vec(&json!({
        "name": "reviews",
        "metadataUrl": reviews_protocol.endpoint(),
    }))
    .unwrap();
    let wrong_identity = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer wrong-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(wrong_identity.status, 403);
    assert!(!String::from_utf8_lossy(&wrong_identity.body).contains("wrong-register"));

    let admitted = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(admitted.status, 201, "{:?}", admitted.body);
    let admitted_body: Value = serde_json::from_slice(&admitted.body).unwrap();
    assert_eq!(admitted_body["state"], "active");

    let federated = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id reviews { body } } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert_eq!(
        federated["data"]["product"]["reviews"][0]["body"],
        "excellent"
    );

    let status = raw_http(
        admin_address,
        "GET",
        "/_router/status",
        &[("authorization", "Bearer status")],
        None,
    )
    .unwrap();
    assert_eq!(status.status, 200);
    let status_text = String::from_utf8(status.body).unwrap();
    assert!(status_text.contains("\"source\":\"dynamic\""));
    for forbidden in [
        "schema-secret",
        "reviews-register",
        "/.well-known/graphql-router",
        reviews.endpoint().as_str(),
    ] {
        assert!(
            !status_text.contains(forbidden),
            "status leaked {forbidden}"
        );
    }
    let metrics = raw_http(
        admin_address,
        "GET",
        "/_router/metrics",
        &[("authorization", "Bearer admin")],
        None,
    )
    .unwrap();
    assert_eq!(metrics.status, 200);
    let metrics: Value = serde_json::from_slice(&metrics.body).unwrap();
    assert!(metrics["router_graphql_requests_total"].as_u64().unwrap() >= 2);
    assert!(metrics["router_subgraph_requests_total"].as_u64().unwrap() >= 2);
    assert_eq!(metrics["router_websocket_rejections_total"], 0);
    assert_eq!(metrics["router_websocket_send_failures_total"], 0);
    // A router without byte routes reports none of their keys.
    assert!(
        metrics
            .as_object()
            .unwrap()
            .keys()
            .all(|key| !key.starts_with("router_byte_route_"))
    );
    assert!(
        metrics["router_composition_success_total"]
            .as_u64()
            .unwrap()
            >= 2
    );
    assert_eq!(metrics["router_subgraph_health"]["reviews"], 1);

    let duplicate = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(duplicate.status, 403);

    // Static configuration belongs to the operator; the administrative
    // surface may remove only process-local dynamic registrations.
    let static_removal = raw_http(
        admin_address,
        "DELETE",
        "/_router/subgraphs/products",
        &[("authorization", "Bearer admin")],
        None,
    )
    .unwrap();
    assert_eq!(static_removal.status, 409);
    let static_still_served = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id reviews { body } } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert_eq!(static_still_served["data"]["product"]["id"], "p1");

    let removed = raw_http(
        admin_address,
        "DELETE",
        "/_router/subgraphs/reviews",
        &[("authorization", "Bearer admin")],
        None,
    )
    .unwrap();
    assert_eq!(removed.status, 200);
    let after_removal = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { reviews { body } } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert!(after_removal["errors"].is_array());

    let malicious = protocol_descriptor(
        "reviews",
        "http://169.254.169.254/latest/meta-data".to_owned(),
        reviews_sdl.endpoint(),
        Vec::new(),
    );
    reviews_protocol.set(malicious, "malicious-override", 200);
    let rejected_override = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(rejected_override.status, 403);
    let rejected_status = raw_http(
        admin_address,
        "GET",
        "/_router/status",
        &[("authorization", "Bearer status")],
        None,
    )
    .unwrap();
    let rejected_status: Value = serde_json::from_slice(&rejected_status.body).unwrap();
    let reviews_status = rejected_status["subgraphs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|subgraph| subgraph["name"] == "reviews")
        .unwrap();
    assert_eq!(reviews_status["state"], "rejected");
    assert_eq!(reviews_status["active"], false);
    assert!(reviews_status["lastError"].as_str().is_some());
    assert!(!reviews_status.to_string().contains("169.254.169.254"));

    let mut wrong_descriptor_identity = protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    );
    wrong_descriptor_identity.subgraph.id =
        SubgraphId::try_from("other-service".to_owned()).unwrap();
    wrong_descriptor_identity.fingerprints.combined =
        wrong_descriptor_identity.combined_fingerprint();
    reviews_protocol.set(wrong_descriptor_identity, "wrong-identity", 200);
    let rejected_identity = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(rejected_identity.status, 403);

    let mut incompatible = protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    );
    incompatible.protocol_version.major = 2;
    reviews_protocol.set(incompatible, "incompatible-major", 200);
    let rejected_protocol = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(rejected_protocol.status, 403);

    reviews_protocol.set_raw("x".repeat(2 * 1024 * 1024 + 1), "oversized", 200);
    let rejected_oversized = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(rejected_oversized.status, 403);

    let sdl_fetches_before_redirect = reviews_sdl.fetches();
    reviews_protocol.redirect_to(reviews_sdl.endpoint());
    let rejected_redirect = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(rejected_redirect.status, 403);
    assert_eq!(
        reviews_sdl.fetches(),
        sdl_fetches_before_redirect,
        "the metadata client must not follow a redirect to another allowed destination"
    );

    reviews_protocol.set(
        protocol_descriptor(
            "reviews",
            reviews.endpoint(),
            reviews_sdl.endpoint(),
            Vec::new(),
        ),
        "valid-again",
        200,
    );

    let readmitted = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(readmitted.status, 201);

    let opens_before_limits = products.opens() + reviews.opens();
    let (field_status, too_many_fields) = router.graphql_response_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id a: name b: name c: name d: name e: name } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert_eq!(field_status, 400);
    assert_eq!(
        too_many_fields["errors"][0]["extensions"]["code"],
        "OPERATION_LIMIT_EXCEEDED"
    );

    let (alias_status, too_many_aliases) = router.graphql_response_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { a:id b:id c:id d:id e:id f:id g:id h:id i:id j:id k:id l:id m:id } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert!(matches!(alias_status, 200 | 400));
    assert!(too_many_aliases["errors"].is_array());

    let (depth_status, too_deep) = router.graphql_response_at(
        "/api/graphql",
        json!({"query": "query { __schema { types { fields { type { ofType { name } } } } } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert!(matches!(depth_status, 200 | 400));
    assert!(too_deep["errors"].is_array());

    let token_heavy_query = format!("query {{ product(id: \"p1\") {{ {} }} }}", "id ".repeat(90));
    let (token_status, too_many_tokens) = router.graphql_response_at(
        "/api/graphql",
        json!({"query": token_heavy_query}),
        &[("authorization", "Bearer product-events")],
    );
    assert!(matches!(token_status, 200 | 400));
    assert!(too_many_tokens["errors"].is_array());
    assert_eq!(
        products.opens() + reviews.opens(),
        opens_before_limits,
        "request/parser/depth/field limits must reject before downstream work"
    );

    let public_oversized = raw_http(
        router.address,
        "POST",
        "/api/graphql",
        &[("authorization", "Bearer product-events")],
        Some(&vec![b' '; 513]),
    )
    .unwrap();
    assert_eq!(public_oversized.status, 413);

    // Valid JSON that would register, so that only its size can refuse it.
    let mut oversized = registration.clone();
    oversized.resize(257, b' ');
    let bounded = raw_http(
        admin_address,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&oversized),
    )
    .unwrap();
    assert_eq!(
        bounded.status,
        413,
        "{}",
        String::from_utf8_lossy(&bounded.body)
    );

    router.stop();

    let (mut restarted, restarted_admin) = TestRouter::spawn_admin(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    restarted.wait_until_ready();
    let restart_status = raw_http(
        restarted_admin,
        "GET",
        "/_router/status",
        &[("authorization", "Bearer status")],
        None,
    )
    .unwrap();
    assert!(
        !String::from_utf8(restart_status.body)
            .unwrap()
            .contains("reviews-service")
    );
    let re_registered = raw_http(
        restarted_admin,
        "POST",
        "/_router/subgraphs",
        &[("authorization", "Bearer reviews-register")],
        Some(&registration),
    )
    .unwrap();
    assert_eq!(re_registered.status, 201);
    restarted.stop();
}

#[test]
fn authenticated_static_router_denies_before_downstream_and_expands_templates() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let product_operations = vec![
        OperationDescriptor {
            root_type: RootOperationType::Query,
            field_name: "product".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization: AuthorizationRequirement::AnyScopes {
                alternatives: vec![
                    ScopeSet {
                        scopes: vec![scope("products.{id}.read")],
                    },
                    ScopeSet {
                        scopes: vec![scope("products.admin")],
                    },
                ],
            },
        },
        OperationDescriptor {
            root_type: RootOperationType::Mutation,
            field_name: "renameProduct".to_owned(),
            arguments: vec![
                ArgumentDescriptor {
                    name: "id".to_owned(),
                    graphql_type: "ID!".to_owned(),
                    required: true,
                },
                ArgumentDescriptor {
                    name: "name".to_owned(),
                    graphql_type: "String!".to_owned(),
                    required: true,
                },
            ],
            authorization: AuthorizationRequirement::AllScopes {
                scopes: vec![scope("products.write")],
            },
        },
        OperationDescriptor {
            root_type: RootOperationType::Subscription,
            field_name: "productChanged".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization: AuthorizationRequirement::Public,
        },
    ];
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        product_operations,
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();

    let opens_before = products.opens() + reviews.opens();
    let unauthenticated = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id } }"}),
        &[],
    );
    assert_eq!(
        unauthenticated["errors"][0]["extensions"]["code"],
        "UNAUTHENTICATED"
    );
    assert_eq!(products.opens() + reviews.opens(), opens_before);

    let malformed_body = serde_json::to_vec(&json!({
        "query": "query { product(id: \"p1\") { id } }"
    }))
    .unwrap();
    let malformed = raw_http(
        router.address,
        "POST",
        "/api/graphql",
        &[("authorization", "Basic invalid")],
        Some(&malformed_body),
    )
    .unwrap();
    assert_eq!(malformed.status, 401);
    assert_eq!(products.opens() + reviews.opens(), opens_before);

    let excluded = router.graphql_at(
        "/api/graphql",
        json!({
            "query": "query Read($id: ID!, $enabled: Boolean!) { product(id: $id) @include(if: $enabled) { id } }",
            "variables": {"id": "p2", "enabled": false}
        }),
        &[],
    );
    assert_eq!(excluded["data"], json!({}));

    let allowed = router.graphql_at(
        "/api/graphql",
        json!({
            "query": "query Read($id: ID!) { product(id: $id) { ...ProductIdentity } } fragment ProductIdentity on Product { id name }",
            "variables": {"id": "p1"}
        }),
        &[("authorization", "Bearer product-p1")],
    );
    assert_eq!(allowed["data"]["product"]["id"], "p1");
    assert!(products.saw_bearer_header());

    let defaulted = router.graphql_at(
        "/api/graphql",
        json!({
            "query": "query Read($id: ID! = \"p1\") { product(id: $id) { id } }"
        }),
        &[("authorization", "Bearer product-p1")],
    );
    assert_eq!(defaulted["data"]["product"]["id"], "p1", "{defaulted}");

    let opens_before_variable_denial = products.opens() + reviews.opens();
    let variable_denied = router.graphql_at(
        "/api/graphql",
        json!({
            "query": "query Read($id: ID!) { product(id: $id) { id } }",
            "variables": {"id": "p2"},
            "extensions": {"graphqlOrmRouterVariables": {"id": "p1"}}
        }),
        &[("authorization", "Bearer product-p1")],
    );
    assert_eq!(
        variable_denied["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{variable_denied}"
    );
    assert_eq!(
        products.opens() + reviews.opens(),
        opens_before_variable_denial
    );

    let inline_excluded = router.graphql_at(
        "/api/graphql",
        json!({
            "query": "query Read($enabled: Boolean!) { ... @include(if: $enabled) { product(id: \"p2\") { id } } }",
            "variables": {"enabled": false}
        }),
        &[],
    );
    assert_eq!(inline_excluded["data"], json!({}));

    let hierarchical = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p2\") { id } }"}),
        &[("authorization", "Bearer product-prefix")],
    );
    assert_eq!(hierarchical["data"]["product"]["id"], "p1");

    let opens_before_multi = products.opens() + reviews.opens();
    let mixed_arguments = router.graphql_at(
        "/api/graphql",
        json!({
            "query": "query { first: product(id: \"p1\") { id } second: product(id: \"p2\") { id } }"
        }),
        &[("authorization", "Bearer product-p1")],
    );
    assert_eq!(
        mixed_arguments["errors"][0]["extensions"]["code"],
        "FORBIDDEN"
    );
    assert_eq!(products.opens() + reviews.opens(), opens_before_multi);

    let admin = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p2\") { id } }"}),
        &[("authorization", "Bearer product-admin")],
    );
    assert_eq!(admin["data"]["product"]["id"], "p1");

    let mutation = router.graphql_at(
        "/api/graphql",
        json!({"query": "mutation { renameProduct(id: \"p1\", name: \"renamed\") { name } }"}),
        &[("authorization", "Bearer product-writer")],
    );
    assert_eq!(mutation["data"]["renameProduct"]["name"], "renamed");

    // A template argument is one plain segment. Separators and wildcards are
    // refused rather than spliced into the required scope.
    let opens_before_segments = products.opens() + reviews.opens();
    for (query, variables) in [
        ("query { product(id: \"p1.x\") { id } }", json!({})),
        (
            "query Read($id: ID!) { product(id: $id) { id } }",
            json!({"id": "p1.x"}),
        ),
    ] {
        let spliced = router.graphql_at(
            "/api/graphql",
            json!({"query": query, "variables": variables}),
            &[("authorization", "Bearer product-nested")],
        );
        assert_eq!(
            spliced["errors"][0]["extensions"]["code"], "FORBIDDEN",
            "{spliced}"
        );
    }
    assert_eq!(products.opens() + reviews.opens(), opens_before_segments);

    // Federation's planner-owned root fields are not client fields. Hive's
    // client API omits them, so validation refuses them before preflight or
    // any downstream work, for anonymous and authorized callers. Preflight
    // would also refuse them; see the catalogue unit test.
    let opens_before_planner_fields = products.opens() + reviews.opens();
    for headers in [&[][..], &[("authorization", "Bearer product-admin")][..]] {
        for query in [
            "{ _entities(representations: [{__typename: \"Product\", id: \"p1\"}]) { __typename } }",
            "{ _service { sdl } }",
        ] {
            let (_, refused) =
                router.graphql_response_at("/api/graphql", json!({"query": query}), headers);
            assert!(refused["data"].is_null(), "{query}: {refused}");
            assert_eq!(
                refused["errors"][0]["extensions"]["code"], "FieldsOnCorrectType",
                "{query}: {refused}"
            );
        }
    }
    assert_eq!(
        products.opens() + reviews.opens(),
        opens_before_planner_fields
    );

    // Introspection is off unless the router configuration enables it.
    for headers in [&[][..], &[("authorization", "Bearer product-admin")][..]] {
        for query in [
            "{ __schema { queryType { name } } }",
            "query { ...Root } fragment Root on Query { __type(name: \"Query\") { name } }",
        ] {
            let (_, introspection) =
                router.graphql_response_at("/api/graphql", json!({"query": query}), headers);
            assert!(
                introspection["data"].is_null(),
                "introspection answered: {introspection}"
            );
            assert_eq!(
                introspection["errors"][0]["extensions"]["code"], "INTROSPECTION_DISABLED",
                "{introspection}"
            );
        }
    }
    let typename = router.graphql_at("/api/graphql", json!({"query": "{ __typename }"}), &[]);
    assert_eq!(typename["data"]["__typename"], "Query", "{typename}");

    router.stop();
}

#[test]
fn authenticated_router_refuses_nested_directive_fields_before_downstream() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_NESTED_DIRECTIVES);
    let reviews_sdl = LoopbackSdl::start(REVIEWS_NESTED_DIRECTIVES);
    let id_argument = || ArgumentDescriptor {
        name: "id".to_owned(),
        graphql_type: "ID!".to_owned(),
        required: true,
    };
    // Every root field is public, so only the composed nested directives can
    // refuse these operations.
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        vec![
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "product".to_owned(),
                arguments: vec![id_argument()],
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Mutation,
                field_name: "renameProduct".to_owned(),
                arguments: vec![
                    id_argument(),
                    ArgumentDescriptor {
                        name: "name".to_owned(),
                        graphql_type: "String!".to_owned(),
                        required: true,
                    },
                ],
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "productChanged".to_owned(),
                arguments: vec![id_argument()],
                authorization: AuthorizationRequirement::Public,
            },
        ],
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();
    let opens = || products.opens() + reviews.opens();

    let opens_before = opens();
    for (query, bearer, code, path) in [
        (
            "query { product(id: \"p1\") { id reviews { body } } }",
            None,
            "UNAUTHENTICATED",
            json!(["product", "reviews"]),
        ),
        (
            "query { product(id: \"p1\") { id label: name } }",
            Some("Bearer product-writer"),
            "FORBIDDEN",
            json!(["product", "label"]),
        ),
        (
            "query { product(id: \"p1\") { ...Naming } } fragment Naming on Product { name }",
            Some("Bearer product-writer"),
            "FORBIDDEN",
            json!(["product", "name"]),
        ),
        (
            "query { product(id: \"p1\") { ... on Product { name } } }",
            None,
            "UNAUTHENTICATED",
            json!(["product", "name"]),
        ),
        (
            "mutation { renameProduct(id: \"p1\", name: \"renamed\") { name } }",
            Some("Bearer product-writer"),
            "FORBIDDEN",
            json!(["renameProduct", "name"]),
        ),
    ] {
        let headers = bearer
            .map(|bearer| vec![("authorization", bearer)])
            .unwrap_or_default();
        let refused = router.graphql_at("/api/graphql", json!({"query": query}), &headers);
        assert_eq!(
            refused["errors"][0]["extensions"]["code"], code,
            "{query}: {refused}"
        );
        assert_eq!(refused["errors"][0]["path"], path, "{query}: {refused}");
        assert!(refused["data"].is_null(), "{query}: {refused}");
        assert!(
            refused["errors"][0]["extensions"].get("outcome").is_none(),
            "the refusal outcome is opt-in: {refused}"
        );
        assert_eq!(opens(), opens_before, "{query} opened a subgraph request");
    }

    let public = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { __typename id } }"}),
        &[],
    );
    assert_eq!(public["data"]["product"]["id"], "p1", "{public}");
    assert_eq!(
        public["data"]["product"]["__typename"], "Product",
        "{public}"
    );

    for bearer in ["Bearer product-p1", "Bearer product-admin"] {
        let allowed = router.graphql_at(
            "/api/graphql",
            json!({"query": "query { product(id: \"p1\") { id name reviews { body } } }"}),
            &[("authorization", bearer)],
        );
        assert_eq!(allowed["data"]["product"]["name"], "desk", "{allowed}");
        assert_eq!(
            allowed["data"]["product"]["reviews"][0]["body"], "excellent",
            "{allowed}"
        );
    }

    // The WebSocket gateway applies the same check at subscription admission.
    let opens_before = opens();
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-events");
    socket.subscribe(
        "nested",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let denial = socket.wait_for_operation_message("nested", "next");
    assert_eq!(
        denial["payload"]["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{denial}"
    );
    assert_eq!(
        denial["payload"]["errors"][0]["path"],
        json!(["productChanged", "name"]),
        "{denial}"
    );
    assert_eq!(opens(), opens_before);
    socket.subscribe(
        "allowed",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    let event = socket.wait_for_operation_message("allowed", "next");
    assert_eq!(
        event["payload"]["data"]["productChanged"]["id"], "p1",
        "{event}"
    );
    socket.close();

    router.stop();
}

/// Every error of a response refused before any subgraph request carries
/// `outcome: "refused"`, in the vocabulary generated services use.
fn assert_refused(case: &str, response: &Value) {
    assert!(response["data"].is_null(), "{case}: {response}");
    let errors = response["errors"].as_array().expect("refusal errors");
    assert!(!errors.is_empty(), "{case}: {response}");
    for error in errors {
        assert_eq!(
            error["extensions"]["outcome"], "refused",
            "{case}: {response}"
        );
    }
}

/// No error of a response that reached a subgraph carries a router-stamped
/// `refused`; a subgraph's own outcome is the only one present.
fn assert_not_refused_by_router(case: &str, response: &Value, subgraph_outcome: Option<&str>) {
    let errors = response["errors"].as_array().expect("downstream errors");
    assert!(!errors.is_empty(), "{case}: {response}");
    for error in errors {
        assert_eq!(
            error["extensions"].get("outcome").and_then(Value::as_str),
            subgraph_outcome,
            "{case}: {response}"
        );
    }
}

#[test]
fn refusal_outcome_marks_only_operations_refused_before_any_subgraph_request() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_NESTED_DIRECTIVES);
    let reviews_sdl = LoopbackSdl::start(REVIEWS_NESTED_DIRECTIVES);
    let id_argument = || ArgumentDescriptor {
        name: "id".to_owned(),
        graphql_type: "ID!".to_owned(),
        required: true,
    };
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        vec![
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "product".to_owned(),
                arguments: vec![id_argument()],
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Mutation,
                field_name: "renameProduct".to_owned(),
                arguments: vec![
                    id_argument(),
                    ArgumentDescriptor {
                        name: "name".to_owned(),
                        graphql_type: "String!".to_owned(),
                        required: true,
                    },
                ],
                authorization: AuthorizationRequirement::AllScopes {
                    scopes: vec![scope("products.write")],
                },
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "productChanged".to_owned(),
                arguments: vec![id_argument()],
                authorization: AuthorizationRequirement::Public,
            },
        ],
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[(REFUSAL_OUTCOME_ENV, "1")],
    );
    router.wait_until_ready();
    let opens = || products.opens() + reviews.opens();
    let writer = [("authorization", "Bearer product-writer")];
    let events = [("authorization", "Bearer product-events")];

    // HTTP: each refusal class, none of which opens a subgraph request.
    let opens_before = opens();
    for (case, payload, headers, code) in [
        (
            "invalid bearer",
            json!({"query": "query { product(id: \"p1\") { id } }"}),
            &[("authorization", "Bearer unknown")][..],
            "UNAUTHENTICATED",
        ),
        (
            "anonymous root",
            json!({"query": "mutation { renameProduct(id: \"p1\", name: \"x\") { id } }"}),
            &[][..],
            "UNAUTHENTICATED",
        ),
        (
            "root scope",
            json!({"query": "mutation { renameProduct(id: \"p1\", name: \"x\") { id } }"}),
            &events[..],
            "FORBIDDEN",
        ),
        (
            "nested scope",
            json!({"query": "mutation { renameProduct(id: \"p1\", name: \"x\") { id name } }"}),
            &writer[..],
            "FORBIDDEN",
        ),
        (
            "nested authentication",
            json!({"query": "query { product(id: \"p1\") { id reviews { body } } }"}),
            &[][..],
            "UNAUTHENTICATED",
        ),
        (
            "parse",
            json!({"query": "query { product(id: \"p1\") { id }"}),
            &writer[..],
            "GRAPHQL_PARSE_FAILED",
        ),
        (
            "validation",
            json!({"query": "query { unknownField }"}),
            &writer[..],
            "FieldsOnCorrectType",
        ),
        (
            "variable coercion",
            json!({"query": "query Read($id: ID!) { product(id: $id) { id } }"}),
            &writer[..],
            "BAD_USER_INPUT",
        ),
        (
            "field limit",
            json!({"query": "query { a: product(id: \"p1\") { id } b: product(id: \"p1\") { id } c: product(id: \"p1\") { id } d: product(id: \"p1\") { id } }"}),
            &writer[..],
            "OPERATION_LIMIT_EXCEEDED",
        ),
        (
            "introspection",
            json!({"query": "{ __schema { queryType { name } } }"}),
            &writer[..],
            "INTROSPECTION_DISABLED",
        ),
        (
            "subscription over HTTP",
            json!({"query": "subscription { productChanged(id: \"p1\") { id } }"}),
            &writer[..],
            "SUBSCRIPTIONS_NOT_SUPPORTED",
        ),
    ] {
        let (_, response) = router.graphql_response_at("/api/graphql", payload, headers);
        assert_eq!(
            response["errors"][0]["extensions"]["code"], code,
            "{case}: {response}"
        );
        assert_refused(case, &response);
        assert_eq!(opens(), opens_before, "{case} opened a subgraph request");
    }
    let get_mutation = raw_http(
        router.address,
        "GET",
        "/api/graphql?query=mutation%20%7B%20renameProduct(id%3A%20%22p1%22%2C%20name%3A%20%22x%22)%20%7B%20id%20%7D%20%7D",
        &[("accept", "application/json"), writer[0]],
        None,
    )
    .unwrap();
    let get_mutation: Value = serde_json::from_slice(&get_mutation.body).unwrap();
    assert_eq!(
        get_mutation["errors"][0]["extensions"]["code"], "MUTATION_NOT_ALLOWED_OVER_HTTP_GET",
        "{get_mutation}"
    );
    assert_refused("mutation over GET", &get_mutation);
    assert_eq!(opens(), opens_before);

    // HTTP: an operation that reached a subgraph is never marked by the
    // router, and a subgraph's own outcome passes through unchanged.
    let downstream = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"downstream-refusal\") { id } }"}),
        &[],
    );
    assert_eq!(
        downstream["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{downstream}"
    );
    assert_not_refused_by_router("downstream refusal", &downstream, None);
    for outcome in [
        None,
        Some("refused"),
        Some("failed"),
        Some("committed"),
        Some("unknown"),
    ] {
        let name = format!("outcome-{}", outcome.unwrap_or("none"));
        let response = router.graphql_at(
            "/api/graphql",
            json!({"query": format!("mutation {{ renameProduct(id: \"p1\", name: \"{name}\") {{ id }} }}")}),
            &writer,
        );
        assert_eq!(
            response["errors"][0]["extensions"]["code"], "CONFLICT",
            "{name}: {response}"
        );
        assert_not_refused_by_router(&name, &response, outcome);
    }
    let (products_before, reviews_before) = (products.opens(), reviews.opens());
    let partial = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"partial\") { id reviews { body } } }"}),
        &[("authorization", "Bearer product-p1")],
    );
    assert!(products.opens() > products_before, "{partial}");
    assert!(reviews.opens() > reviews_before, "{partial}");
    assert_eq!(
        partial["errors"][0]["extensions"]["service"], "reviews",
        "{partial}"
    );
    assert_not_refused_by_router("partial execution", &partial, None);

    // WebSocket: gateway, plugin and Hive refusals are marked; a forwarded
    // operation that reached a subgraph is not, even on the same connection.
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-writer");
    socket.subscribe(
        "downstream",
        "mutation { renameProduct(id: \"p1\", name: \"outcome-none\") { id } }",
    );
    let downstream = socket.wait_for_operation_message("downstream", "next");
    assert_not_refused_by_router("websocket downstream", &downstream["payload"], None);
    socket.subscribe(
        "committed",
        "mutation { renameProduct(id: \"p1\", name: \"outcome-committed\") { id } }",
    );
    let committed = socket.wait_for_operation_message("committed", "next");
    assert_not_refused_by_router(
        "websocket committed",
        &committed["payload"],
        Some("committed"),
    );
    let opens_before = opens();
    socket.subscribe(
        "nested",
        "mutation { renameProduct(id: \"p1\", name: \"x\") { id name } }",
    );
    let nested = socket.wait_for_operation_message("nested", "next");
    assert_eq!(
        nested["payload"]["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{nested}"
    );
    assert_refused("websocket nested scope", &nested["payload"]);
    for (id, query, code) in [
        (
            "validation",
            "query { unknownField }",
            "GRAPHQL_VALIDATION_FAILED",
        ),
        (
            "coercion",
            "query Read($id: ID!) { product(id: $id) { id } }",
            "BAD_USER_INPUT",
        ),
        (
            "ambiguous",
            "query A { product(id: \"p1\") { id } } query B { product(id: \"p1\") { id } }",
            "GRAPHQL_VALIDATION_FAILED",
        ),
    ] {
        socket.subscribe(id, query);
        let error = socket.wait_for_operation_message(id, "error");
        assert_eq!(
            error["payload"][0]["extensions"]["code"], code,
            "{id}: {error}"
        );
        for error in error["payload"].as_array().unwrap() {
            assert_eq!(error["extensions"]["outcome"], "refused", "{id}: {error}");
        }
    }
    assert_eq!(
        opens(),
        opens_before,
        "a WebSocket refusal opened a subgraph request"
    );
    socket.close();

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-events");
    socket.subscribe(
        "root",
        "mutation { renameProduct(id: \"p1\", name: \"x\") { id } }",
    );
    let root = socket.wait_for_operation_message("root", "next");
    assert_eq!(
        root["payload"]["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{root}"
    );
    assert_refused("websocket root scope", &root["payload"]);
    assert_eq!(opens(), opens_before);
    socket.close();

    router.stop();
}

#[test]
fn authenticated_websocket_uses_provider_clock_and_rejects_clock_failure() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    for mode in [
        "auth-subscriptions-clock-past",
        "auth-subscriptions-clock-ahead",
        "auth-subscriptions-clock-error",
    ] {
        let mut router = TestRouter::spawn_authenticated_mode(
            mode,
            products.endpoint(),
            reviews.endpoint(),
            products_sdl.endpoint(),
            reviews_sdl.endpoint(),
            products_protocol.endpoint(),
            reviews_protocol.endpoint(),
        );
        router.wait_until_ready();
        let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
        if mode == "auth-subscriptions-clock-error" {
            let opens_before = products.opens();
            socket.send_json(&json!({
                "type": "connection_init",
                "payload": {"authorization": "Bearer product-events"}
            }));
            assert_eq!(
                socket.wait_for_close_before(Instant::now() + TEST_TIMEOUT),
                1011
            );
            assert_eq!(products.opens(), opens_before);
        } else {
            socket.connection_init_bearer("product-events");
            socket.subscribe(
                "clock",
                r#"subscription { productChanged(id: "p1") { id } }"#,
            );
            assert_eq!(
                socket.wait_for_operation_message("clock", "next")["payload"]["data"]["productChanged"]
                    ["id"],
                "p1"
            );
            assert_eq!(
                socket.wait_for_close_before(Instant::now() + TEST_TIMEOUT),
                4401
            );
        }
        router.stop();
    }
}

#[test]
fn established_websocket_respects_the_role_authority_deadline() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let temp = TemporaryConfig::new();
    let control = temp.directory.join("authority");
    publish_authority(&control, "state=fresh\nclock_ms=0\n");
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(AUTHORITY_CONTROL_ENV, &control)
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("authority router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();
    let subscription = r#"subscription { productChanged(id: "p1") { id } }"#;
    let assert_unavailable = |message: &Value| {
        assert_eq!(message["type"], "error", "{message}");
        assert_eq!(
            message["payload"][0]["extensions"]["code"], "UNAUTHENTICATED",
            "{message}"
        );
    };

    let mut role = TestWebSocket::connect_at(router.address, "/api/graphql");
    role.connection_init_bearer("role-events");
    role.subscribe("held", subscription);
    assert_eq!(
        role.wait_for_operation_message("held", "next")["payload"]["data"]["productChanged"]["id"],
        "p1"
    );
    // Fresh expansions renew the deadline: the connection outlives several.
    for clock_ms in [301, 602, 903] {
        publish_authority(&control, &format!("state=fresh\nclock_ms={clock_ms}\n"));
        wait_for_authority(&control, 1, clock_ms);
    }
    let mut direct = TestWebSocket::connect_at(router.address, "/api/graphql");
    direct.connection_init_bearer("product-events");
    direct.subscribe("direct", subscription);
    direct.wait_for_operation_message("direct", "next");

    // The authority goes stale: the held subscription ends, and new operations
    // are refused, while the connection itself stays open.
    publish_authority(&control, "state=stale\nclock_ms=1204\n");
    assert_unavailable(&role.wait_for_operation_message("held", "error"));
    role.subscribe("after", subscription);
    assert_unavailable(&role.wait_for_operation_message("after", "error"));
    role.subscribe("query", r#"query { product(id: "p1") { id } }"#);
    assert_unavailable(&role.wait_for_operation_message("query", "error"));

    // Direct scopes do not depend on the authority.
    direct.subscribe("direct-2", subscription);
    direct.wait_for_operation_message("direct-2", "next");

    // A refreshed authority restores the same role-bearing connection.
    publish_authority(&control, "state=fresh\nclock_ms=1204\n");
    role.subscribe("renewed", subscription);
    assert_eq!(
        role.wait_for_operation_message("renewed", "next")["payload"]["data"]["productChanged"]["id"],
        "p1"
    );
    router.stop();
}

#[test]
fn refreshed_role_catalogue_applies_to_established_websockets() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let temp = TemporaryConfig::new();
    let control = temp.directory.join("authority");
    // A long deadline: only the generation can trigger re-expansion here.
    let catalogue = |generation: u64, scopes: &str| {
        publish_authority(
            &control,
            &format!("state=fresh\ngeneration={generation}\nscopes={scopes}\nlifetime_ms=600000\n"),
        );
    };
    catalogue(1, "products.p1.events products.failure.events");
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(AUTHORITY_CONTROL_ENV, &control)
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("authority router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();
    let p1 = r#"subscription { productChanged(id: "p1") { id } }"#;

    let mut role = TestWebSocket::connect_at(router.address, "/api/graphql");
    role.connection_init_bearer("role-events");
    role.subscribe("held", p1);
    role.wait_for_operation_message("held", "next");
    let mut direct = TestWebSocket::connect_at(router.address, "/api/graphql");
    direct.connection_init_bearer("product-events");
    direct.subscribe("direct", p1);
    direct.wait_for_operation_message("direct", "next");

    // An unrelated catalogue change leaves the effective scopes identical: the
    // held subscription keeps running after the generation is re-expanded.
    catalogue(2, "products.failure.events products.p1.events");
    wait_for_authority(&control, 2, 0);
    role.subscribe("same", p1);
    let message = role.next_message();
    assert_eq!(
        (message["id"].as_str(), message["type"].as_str()),
        (Some("same"), Some("next")),
        "identical effective scopes must not end the held subscription: {message}"
    );

    // The refreshed catalogue removes the authorizing scope while the role
    // stays known. Without any client message, every subscription on the
    // connection ends with the authorization-changed error.
    catalogue(3, "products.failure.events");
    let mut ended = std::collections::BTreeSet::new();
    while ended.len() < 2 {
        let message = role.next_message();
        assert_eq!(
            message["type"], "error",
            "no further events may arrive: {message}"
        );
        assert_eq!(
            message["payload"][0]["extensions"]["code"], "SUBSCRIPTION_AUTHORIZATION_CHANGED",
            "{message}"
        );
        ended.insert(message["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(ended, ["held", "same"].map(str::to_owned).into());

    // Resubscribing is authorized against the new catalogue and refused.
    role.subscribe("again", p1);
    let refused = role.next_message();
    assert_eq!(
        (refused["id"].as_str(), refused["type"].as_str()),
        (Some("again"), Some("next")),
        "{refused}"
    );
    assert!(refused["payload"].get("data").is_none(), "{refused}");
    assert_eq!(
        refused["payload"]["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{refused}"
    );
    role.wait_for_operation_message("again", "complete");
    // Direct scopes are unaffected by catalogue generations.
    direct.subscribe("direct-2", p1);
    direct.wait_for_operation_message("direct-2", "next");

    // Restoring the scope authorizes the next operation again.
    catalogue(4, "products.p1.events products.failure.events");
    role.subscribe("restored", p1);
    role.wait_for_operation_message("restored", "next");
    router.stop();
}

#[test]
fn websocket_revoked_credential_closes_with_4401() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let temp = TemporaryConfig::new();
    let control = temp.directory.join("authority");
    publish_authority(
        &control,
        "state=fresh\ngeneration=1\nscopes=products.p1.events products.failure.events\nlifetime_ms=600000\n",
    );
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(AUTHORITY_CONTROL_ENV, &control)
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("authority router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();
    let p1 = r#"subscription { productChanged(id: "p1") { id } }"#;

    let mut role = TestWebSocket::connect_at(router.address, "/api/graphql");
    role.connection_init_bearer("role-events");
    role.subscribe("held", p1);
    role.wait_for_operation_message("held", "next");

    // Revoking the credential must close the socket with 4401 rather than
    // leaving it open as temporarily unavailable.
    publish_authority(
        &control,
        "state=revoked\ngeneration=2\nscopes=products.p1.events\nlifetime_ms=600000\n",
    );
    let code = role.wait_for_close_before(Instant::now() + TEST_TIMEOUT);
    assert_eq!(code, 4401, "revoked credential must close with 4401");

    // Direct-scope connections (no authority_valid_until) must also close with
    // 4401 when the verification key generation advances and revokes the key.
    let mut direct = TestWebSocket::connect_at(router.address, "/api/graphql");
    direct.connection_init_bearer("product-events");
    direct.subscribe("direct-held", p1);
    direct.wait_for_operation_message("direct-held", "next");

    publish_authority(&control, "key_generation=2\nkey_revoked=true\n");
    let direct_code = direct.wait_for_close_before(Instant::now() + TEST_TIMEOUT);
    assert_eq!(
        direct_code, 4401,
        "direct-scope socket must close with 4401 on signing key revocation"
    );

    // A key set that can no longer verify (stale after failed refreshes)
    // must not leave an open socket running on the old verification.
    publish_authority(&control, "key_generation=2\n");
    let mut stale = TestWebSocket::connect_at(router.address, "/api/graphql");
    stale.connection_init_bearer("product-events");
    stale.subscribe("stale-held", p1);
    stale.wait_for_operation_message("stale-held", "next");
    publish_authority(&control, "key_generation=2\nkey_stale=true\n");
    let stale_code = stale.wait_for_close_before(Instant::now() + TEST_TIMEOUT);
    assert_eq!(
        stale_code, 4401,
        "direct-scope socket must close with 4401 when keys cannot be confirmed"
    );
    router.stop();
}

/// Starts an `auth-subscriptions` router child with the given authority
/// control content. The returned guard keeps its loopback services alive.
fn start_authority_router(authority: &str) -> (TestRouter, PathBuf, Box<dyn std::any::Any>) {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let temp = TemporaryConfig::new();
    let control = temp.directory.join("authority");
    publish_authority(&control, authority);
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(AUTHORITY_CONTROL_ENV, &control)
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("authority router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();
    let guard = Box::new((
        products,
        reviews,
        products_sdl,
        reviews_sdl,
        products_protocol,
        reviews_protocol,
        temp,
    ));
    (router, control, guard)
}

#[test]
fn websocket_handshake_binds_the_key_generation_that_verified_the_bearer() {
    let p1 = r#"subscription { productChanged(id: "p1") { id } }"#;

    // Public handshake: the key set reports no generation when sampled, and
    // a refresh commits while the bearer is verified. The socket must still
    // track the generation, so a later stale key set closes it.
    let (mut router, control, _guard) =
        start_authority_router("key_recovers_on_authentication=1\n");
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-events");
    socket.subscribe("held", p1);
    socket.wait_for_operation_message("held", "next");
    publish_authority(
        &control,
        "key_recovers_on_authentication=1\nkey_stale=true\n",
    );
    let code = socket.wait_for_close_before(Instant::now() + TEST_TIMEOUT);
    assert_eq!(
        code, 4401,
        "a socket verified during a key-set refresh must keep watching the key set"
    );
    router.stop();

    // Private subscription handshake: the public handshake sees no
    // generation on either read, and the refresh commits while the private
    // handshake verifies the forwarded bearer. Its operations must still be
    // re-checked once the key set goes stale.
    let (mut router, control, _guard) =
        start_authority_router("key_recovers_on_authentication=2\n");
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-events");
    socket.subscribe("first", p1);
    socket.wait_for_operation_message("first", "next");
    publish_authority(
        &control,
        "key_recovers_on_authentication=2\nkey_stale=true\n",
    );
    socket.subscribe("second", p1);
    let deadline = Instant::now() + TEST_TIMEOUT;
    let outcome = loop {
        assert!(
            Instant::now() < deadline,
            "no outcome for the second operation"
        );
        let message = socket.next_message();
        if message["id"] == "second" && (message["type"] == "next" || message["type"] == "error") {
            break message;
        }
    };
    // A refused operation reports the refusal instead of subscription data.
    assert!(
        outcome["payload"].get("data").is_none_or(Value::is_null),
        "{outcome}"
    );
    assert_eq!(
        outcome["payload"]["errors"][0]["extensions"]["code"], "UNAUTHENTICATED",
        "an operation on a private connection verified during a key-set refresh must be re-checked: {outcome}"
    );
    router.stop();
}

#[test]
fn websocket_idle_watchdog_pings_and_closes_unresponsive_connections() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(WS_IDLE_TIMEOUT_MS_ENV, "800")
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("subscription router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();

    // A client that ignores server pings is closed with 4408 after idle_timeout.
    let mut silent = TestWebSocket::connect_at(router.address, "/api/graphql");
    silent.connection_init_bearer("product-events");
    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut saw_ping = false;
    let close_code = loop {
        let (opcode, payload) = read_websocket_frame_before(&mut silent.stream, deadline)
            .expect("router should send ping and idle close");
        match opcode {
            0x9 => saw_ping = true, // intentionally do not reply with Pong
            0x8 if payload.len() >= 2 => {
                break u16::from_be_bytes([payload[0], payload[1]]);
            }
            _ => {}
        }
    };
    assert!(
        saw_ping,
        "router watchdog should send a protocol Ping before idle close"
    );
    assert_eq!(
        close_code, 4408,
        "idle unresponsive socket must close with 4408"
    );

    // A client that answers server pings with Pong stays alive past idle_timeout.
    let mut responsive = TestWebSocket::connect_at(router.address, "/api/graphql");
    responsive.connection_init_bearer("product-events");
    let keepalive_until = Instant::now() + Duration::from_millis(1_200);
    let keepalive_deadline = Instant::now() + TEST_TIMEOUT;
    let mut pongs_sent = 0_usize;
    while pongs_sent < 2 || Instant::now() < keepalive_until {
        let (opcode, payload) =
            read_websocket_frame_before(&mut responsive.stream, keepalive_deadline)
                .expect("responsive socket should receive pings without closing");
        assert_ne!(
            opcode, 0x8,
            "responsive socket must not close on idle timeout"
        );
        if opcode == 0x9 {
            write_websocket_frame(&mut responsive.stream, 0xA, &payload).unwrap();
            pongs_sent += 1;
        }
    }
    assert!(
        pongs_sent >= 2,
        "expected multiple ping/pong cycles, got {pongs_sent}"
    );
    responsive.subscribe("still-open", r#"query { product(id: "p1") { id } }"#);
    let reply = responsive.wait_for_operation_message("still-open", "next");
    assert_eq!(reply["payload"]["data"]["product"]["id"], "p1");
    router.stop();
}

#[test]
fn server_initiated_websocket_close_shuts_down_transport_after_grace_period() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(WS_IDLE_TIMEOUT_MS_ENV, "1500")
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("subscription router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();

    // Helper: assert the server shuts down the TCP transport after the grace
    // period even though the client never echoes a Close frame or closes TCP.
    let assert_transport_closed = |label: &str, stream: &mut TcpStream| {
        // 5 s of headroom over the 1 s close grace period, while still catching
        // multi-second stalls in transport teardown.
        stream
            .set_read_timeout(Some(Duration::from_secs(6)))
            .expect("set read timeout");
        let mut buf = [0_u8; 64];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => return,
                Ok(_) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return;
                }
                Err(error) => {
                    panic!(
                        "{label}: server must shut down TCP transport after close grace period, got {error}"
                    );
                }
            }
        }
    };

    // Case 1: connection_init timeout (4408) without client Close reply.
    let mut init_timeout_ws = TestWebSocket::connect_at(router.address, "/api/graphql");
    let init_close = init_timeout_ws.wait_for_close_before(Instant::now() + TEST_TIMEOUT);
    assert_eq!(init_close, 4408);
    assert_transport_closed("connection_init timeout", &mut init_timeout_ws.stream);

    // Case 2: idle timeout (4408) fills max_connections (2); clients ignore
    // the Close handshake and hold TCP open. Their connection slots must be
    // released AND their transports shut down after the grace period.
    let mut idle_a = TestWebSocket::connect_at(router.address, "/api/graphql");
    idle_a.connection_init_bearer("product-events");
    let mut idle_b = TestWebSocket::connect_at(router.address, "/api/graphql");
    idle_b.connection_init_bearer("product-events");

    let wait_for_silent_close = |stream: &mut TcpStream, deadline: Instant| -> u16 {
        loop {
            let (opcode, payload) = read_websocket_frame_before(stream, deadline)
                .expect("silent socket should receive server Close frame");
            if opcode == 0x8 && payload.len() >= 2 {
                return u16::from_be_bytes([payload[0], payload[1]]);
            }
            // Deliberately ignore server Ping frames without replying Pong.
        }
    };

    assert_eq!(
        wait_for_silent_close(&mut idle_a.stream, Instant::now() + TEST_TIMEOUT),
        4408
    );
    assert_eq!(
        wait_for_silent_close(&mut idle_b.stream, Instant::now() + TEST_TIMEOUT),
        4408
    );

    // Neither idle socket holds a connection slot anymore: a fresh client
    // connects and runs while both silent client TCP sockets are still alive.
    let mut fresh = TestWebSocket::connect_at(router.address, "/api/graphql");
    fresh.connection_init_bearer("product-events");
    fresh.subscribe("slot-check", r#"query { product(id: "p1") { id } }"#);
    let reply = fresh.wait_for_operation_message("slot-check", "next");
    assert_eq!(reply["payload"]["data"]["product"]["id"], "p1");

    // Both silent sockets must have their underlying TCP transport closed by
    // the server after the close grace period.
    assert_transport_closed("idle socket a", &mut idle_a.stream);
    assert_transport_closed("idle socket b", &mut idle_b.stream);
    fresh.close();

    // Case 3: server-initiated close returned directly from frame handling
    // (invalid bearer credential 4401) without a client Close reply also
    // shuts down the TCP transport after the grace period.
    let mut invalid_auth = TestWebSocket::connect_at(router.address, "/api/graphql");
    invalid_auth.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": "Bearer invalid-token"}
    }));
    assert_eq!(
        wait_for_silent_close(&mut invalid_auth.stream, Instant::now() + TEST_TIMEOUT),
        4401
    );
    assert_transport_closed("invalid auth close", &mut invalid_auth.stream);

    // Case 4: max_connections refusal (1013) on a pending socket that
    // upgraded before capacity filled and then authenticates once the
    // authenticated budget (2) is full.
    let mut hold_a = TestWebSocket::connect_at(router.address, "/api/graphql");
    hold_a.connection_init_bearer("product-events");
    let mut hold_b = TestWebSocket::connect_at(router.address, "/api/graphql");
    let mut over_limit = TestWebSocket::connect_at(router.address, "/api/graphql");
    hold_b.connection_init_bearer("product-events");
    over_limit.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": "Bearer product-events"}
    }));
    assert_eq!(
        wait_for_silent_close(&mut over_limit.stream, Instant::now() + TEST_TIMEOUT),
        1013
    );
    assert_transport_closed("max_connections 1013 close", &mut over_limit.stream);
    hold_a.close();
    hold_b.close();

    router.stop();
}

#[test]
fn websocket_oversized_frame_header_is_rejected_before_payload_arrives() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(WS_MAX_CLIENT_MESSAGE_BYTES_ENV, "256")
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("subscription router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();

    let mut ws = TestWebSocket::connect_at(router.address, "/api/graphql");
    ws.connection_init_bearer("product-events");

    // Send only the masked frame header declaring 512 payload bytes (> 256 limit,
    // < 65536 default) with zero payload bytes. The codec must reject it immediately.
    let declared_len: u16 = 512;
    let mut header = Vec::with_capacity(8);
    header.push(0x81); // FIN + Text
    header.push(0x80 | 126); // Masked + 16-bit extended length
    header.extend_from_slice(&declared_len.to_be_bytes());
    header.extend_from_slice(&[0x13, 0x37, 0xC0, 0xDE]); // Masking key
    ws.stream.write_all(&header).unwrap();
    ws.stream.flush().unwrap();

    let code = ws.wait_for_close_before(Instant::now() + TEST_TIMEOUT);
    assert_eq!(
        code, 4400,
        "codec frame limit must close oversized frame header with 4400"
    );
    router.stop();
}

#[test]
fn websocket_upgrade_rejects_duplicate_authorization_headers() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let child = Command::new(env::current_exe().expect("test executable path"))
        .args(["--exact", "router_child_entrypoint", "--nocapture"])
        .env(CHILD_ENV, "auth-subscriptions")
        .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
        .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
        .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
        .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
        .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
        .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
        .env("RUST_TEST_THREADS", "1")
        .env("RUST_LOG", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("subscription router child should start");
    let mut router = TestRouter::from_child(child, false).0;
    router.wait_until_ready();

    let mut stream = TcpStream::connect_timeout(&router.address, Duration::from_secs(2))
        .expect("router should accept loopback connection");
    stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    write!(
        stream,
        "GET /api/graphql HTTP/1.1\r\n\
         Host: {}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: graphql-transport-ws\r\n\
         Authorization: Bearer product-events\r\n\
         Authorization: Bearer product-admin\r\n\r\n",
        router.address
    )
    .unwrap();
    let (head, _) = read_head_and_body(&mut stream).expect("upgrade refusal response");
    assert!(
        head.starts_with("HTTP/1.1 401 "),
        "duplicate Authorization on WebSocket upgrade must return 401: {head}"
    );
    router.stop();
}

#[test]
fn authenticated_public_websocket_enforces_lifecycle_and_routes_upstream_websocket() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        vec![
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "product".to_owned(),
                arguments: vec![ArgumentDescriptor {
                    name: "id".to_owned(),
                    graphql_type: "ID!".to_owned(),
                    required: true,
                }],
                authorization: AuthorizationRequirement::Authenticated,
            },
            OperationDescriptor {
                root_type: RootOperationType::Mutation,
                field_name: "renameProduct".to_owned(),
                arguments: vec![
                    ArgumentDescriptor {
                        name: "id".to_owned(),
                        graphql_type: "ID!".to_owned(),
                        required: true,
                    },
                    ArgumentDescriptor {
                        name: "name".to_owned(),
                        graphql_type: "String!".to_owned(),
                        required: true,
                    },
                ],
                authorization: AuthorizationRequirement::Authenticated,
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "productChanged".to_owned(),
                arguments: vec![ArgumentDescriptor {
                    name: "id".to_owned(),
                    graphql_type: "ID!".to_owned(),
                    required: true,
                }],
                authorization: AuthorizationRequirement::AllScopes {
                    scopes: vec![scope("products.{id}.events")],
                },
            },
        ],
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[(
            SUBGRAPH_ERROR_SETTINGS_ENV,
            r#"{"maskSubgraphErrors":"none"}"#,
        )],
    );
    router.wait_until_ready();

    let opens_before = products.opens();
    let mut timed_out = TestWebSocket::connect_at(router.address, "/api/graphql");
    assert_eq!(timed_out.wait_for_close(), 4408);

    let mut invalid = TestWebSocket::connect_at(router.address, "/api/graphql");
    invalid.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": "Bearer rejected"}
    }));
    assert_eq!(invalid.wait_for_close(), 4401);
    assert_eq!(products.opens(), opens_before);

    let mut denied = TestWebSocket::connect_at(router.address, "/api/graphql");
    denied.connection_init_bearer("product-events");
    denied.subscribe_with_variables_and_extensions(
        "denied",
        "subscription EndpointEvents($Id: ID!) { productChanged(id: $Id) { id name } }",
        json!({"Id": "p2"}),
        json!({"graphqlOrmRouterVariables": {"Id": "p1"}}),
    );
    let denial = denied.wait_for_operation_message("denied", "next");
    assert_eq!(
        denial["payload"]["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{denial}"
    );
    assert_eq!(products.opens(), opens_before);
    denied.close();

    let mut first = TestWebSocket::connect_at(router.address, "/api/graphql");
    first.connection_init_bearer("product-events");
    first.subscribe_with_variables(
        "filtered",
        "subscription EndpointEvents($Id: ID!) { productChanged(id: $Id) { id name } }",
        json!({"Id": "p1"}),
    );
    let first_event = first.wait_for_operation_message("filtered", "next");
    assert_eq!(
        first_event["payload"]["data"]["productChanged"]["name"], "websocket",
        "{first_event}"
    );
    assert!(products.saw_bearer_header());

    // An unauthenticated socket holds only the pre-authentication budget, so
    // it cannot take the authenticated capacity the second caller needs.
    let mut pending = TestWebSocket::connect_at(router.address, "/api/graphql");
    let mut second = TestWebSocket::connect_at(router.address, "/api/graphql");
    second.connection_init_bearer("product-events");
    pending.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": "Bearer product-events"}
    }));
    assert_eq!(
        pending.wait_for_close(),
        1013,
        "authenticated capacity is charged only after the credential validates"
    );
    second.subscribe(
        "second",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    assert_eq!(
        second.wait_for_operation_message("second", "next")["payload"]["data"]["productChanged"]["id"],
        "p1"
    );
    assert_eq!(
        websocket_upgrade_status(router.address, "/api/graphql"),
        503,
        "the process-wide WebSocket connection bound must reject before upgrade"
    );

    first.subscribe(
        "other",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    let _ = first.wait_for_operation_message("other", "next");
    first.subscribe(
        "over-limit",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    let limited = first.wait_for_operation_message("over-limit", "error");
    assert_eq!(
        limited["payload"][0]["extensions"]["code"],
        "SUBSCRIPTION_LIMIT_EXCEEDED"
    );

    first.close();
    second.close();

    let mut reconnected = TestWebSocket::connect_at(router.address, "/api/graphql");
    reconnected.connection_init_bearer("product-events");
    reconnected.subscribe(
        "fresh",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    assert_eq!(
        reconnected.wait_for_operation_message("fresh", "next")["id"],
        "fresh"
    );
    reconnected.close();

    let mut idle_first = TestWebSocket::connect_at(router.address, "/api/graphql");
    let mut idle_second = TestWebSocket::connect_at(router.address, "/api/graphql");
    assert_eq!(
        websocket_upgrade_status(router.address, "/api/graphql"),
        503,
        "unauthenticated sockets are bounded by their own pre-authentication budget"
    );
    idle_first.close();
    idle_second.close();

    for index in 0..8 {
        let mut churned = TestWebSocket::connect_at(router.address, "/api/graphql");
        churned.connection_init_bearer("product-events");
        let id = format!("churn-{index}");
        churned.subscribe(&id, "subscription { productChanged(id: \"p1\") { id } }");
        assert_eq!(churned.wait_for_operation_message(&id, "next")["id"], id);
        churned.close();
    }

    let mut oversized = TestWebSocket::connect_at(router.address, "/api/graphql");
    oversized.connection_init_bearer("product-events");
    oversized.send_oversized_text_frame();
    oversized.wait_for_disconnect_without_close_code(1011);
    // No wait for its permit: even if the dropped socket still holds one,
    // `failing` and later `expiring` fit within the two-connection budget.

    let mut failing = TestWebSocket::connect_at(router.address, "/api/graphql");
    failing.connection_init_bearer("product-events");
    failing.subscribe(
        "live-events",
        "subscription ProductEvents { productChanged(id: \"p1\") { id } }",
    );
    assert_eq!(
        failing.wait_for_operation_message("live-events", "next")["id"],
        "live-events"
    );
    failing.subscribe(
        "rename-once",
        "mutation RenameProduct { renameProduct(id: \"p1\", name: \"renamed\") { id name } }",
    );
    assert_eq!(
        failing.wait_for_operation_message("rename-once", "next")["id"],
        "rename-once"
    );
    assert_eq!(
        failing.wait_for_operation_message("rename-once", "complete")["id"],
        "rename-once",
        "a one-shot mutation must complete without closing or retiring its sibling subscription"
    );
    failing.subscribe(
        "downstream-graphql-error",
        r#"query ErrorExample { product(id: "failure") { id } }"#,
    );
    let error = failing.wait_for_operation_message("downstream-graphql-error", "next");
    assert_eq!(
        error["payload"]["errors"][0],
        json!({
            "message": "test-owned downstream failure",
            "path": ["product"],
            "extensions": {"code": "SUBGRAPH_FAILURE"}
        })
    );
    failing.wait_for_operation_message("downstream-graphql-error", "complete");
    failing.subscribe(
        "failing-events",
        "subscription { productChanged(id: \"failure\") { id } }",
    );
    let failure = failing.wait_for_operation_failure("failing-events");
    assert_eq!(failure["id"], "failing-events");
    failing.subscribe(
        "rename-after-failure",
        "mutation RenameProduct { renameProduct(id: \"p1\", name: \"renamed\") { id } }",
    );
    assert_eq!(
        failing.wait_for_operation_message("rename-after-failure", "next")["id"],
        "rename-after-failure",
        "an upstream subscription failure must not close the downstream socket"
    );
    assert_eq!(
        failing.wait_for_operation_message("rename-after-failure", "complete")["id"],
        "rename-after-failure"
    );
    failing.complete("live-events");
    // `close` waits for the router's reply, sent after it frees the permit.
    failing.close();

    let healthy_after_failure = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert_eq!(healthy_after_failure["data"]["product"]["id"], "p1");

    let mut expiring = TestWebSocket::connect_at(router.address, "/api/graphql");
    expiring.connection_init_bearer("short-lived");
    assert_eq!(expiring.wait_for_close(), 4401);

    router.stop();
}

#[test]
fn public_http_subscription_streams_are_refused_before_upstream_work() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V2);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    // `product` and `productChanged` are public, so an anonymous Hive-native
    // stream would open; `productChangedV2` carries a variable-bound scope.
    let operations = authenticated_product_operations(true)
        .into_iter()
        .map(|mut operation| {
            if matches!(operation.field_name.as_str(), "product" | "productChanged") {
                operation.authorization = AuthorizationRequirement::Public;
            }
            operation
        })
        .collect();
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        operations,
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();

    let public = json!({"query": "subscription Public { productChanged(id: \"p1\") { id name } }"});
    let scoped = json!({
        "query": "subscription Scoped($Id: ID!) { productChangedV2(id: $Id) { id name } }",
        "variables": {"Id": "p2"}
    });
    let bearer = [("authorization", "Bearer product-events")];
    let anonymous: &[(&str, &str)] = &[];
    let cases = [
        ("anonymous SSE", "text/event-stream", &public, anonymous),
        ("anonymous multipart", "multipart/mixed", &public, anonymous),
        ("bearer SSE", "text/event-stream", &public, &bearer[..]),
        ("bearer multipart", "multipart/mixed", &public, &bearer[..]),
        (
            "bearer SSE, variable-bound scope",
            "text/event-stream",
            &scoped,
            &bearer[..],
        ),
        (
            "bearer Apollo multipart, variable-bound scope",
            "multipart/mixed;subscriptionSpec=\"1.0\"",
            &scoped,
            &bearer[..],
        ),
        (
            "anonymous dual JSON and SSE",
            "application/json, text/event-stream",
            &public,
            anonymous,
        ),
        ("bearer JSON only", "application/json", &public, &bearer[..]),
    ];
    let opens_before = products.opens();
    for (case, accept, payload, credentials) in cases {
        let mut headers = vec![("accept", accept)];
        headers.extend_from_slice(credentials);
        let body = serde_json::to_vec(payload).unwrap();
        let response = raw_http_within(
            router.address,
            "POST",
            "/api/graphql",
            &headers,
            Some(&body),
            HTTP_STREAM_PROBE,
        )
        .unwrap_or_else(|error| {
            panic!("{case}: the router must answer with a finite refusal, not a stream: {error}")
        });
        assert_http_subscription_refused(case, &response);
        assert_eq!(
            products.opens(),
            opens_before,
            "{case}: the refusal must precede any upstream subscription"
        );
    }

    let mut get_url = Url::parse("http://router/api/graphql").unwrap();
    get_url.query_pairs_mut().append_pair(
        "query",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let get_path = format!("{}?{}", get_url.path(), get_url.query().unwrap());
    for (case, credentials) in [
        ("anonymous GET SSE", &[][..]),
        ("bearer GET SSE", &bearer[..]),
    ] {
        let mut headers = vec![("accept", "text/event-stream")];
        headers.extend_from_slice(credentials);
        let response = raw_http_within(
            router.address,
            "GET",
            &get_path,
            &headers,
            None,
            HTTP_STREAM_PROBE,
        )
        .unwrap_or_else(|error| {
            panic!("{case}: the router must answer with a finite refusal, not a stream: {error}")
        });
        assert_http_subscription_refused(case, &response);
    }

    // Hive also serves the GraphQL handler on every sub-path of the GraphQL
    // path (its persisted-document route). Each one must stay guarded.
    let public_body = serde_json::to_vec(&public).unwrap();
    for path in [
        "/api/graphql/",
        "/api/graphql/x",
        "/api/graphql/sha256:abc",
        "/api/graphql/x/y",
    ] {
        for (accept, credentials) in [
            ("text/event-stream", anonymous),
            ("multipart/mixed", &bearer[..]),
        ] {
            let case = format!("POST {path} with {accept}");
            let mut headers = vec![("accept", accept)];
            headers.extend_from_slice(credentials);
            let response = raw_http_within(
                router.address,
                "POST",
                path,
                &headers,
                Some(&public_body),
                HTTP_STREAM_PROBE,
            )
            .unwrap_or_else(|error| panic!("{case}: expected a finite refusal: {error}"));
            assert_http_subscription_refused(&case, &response);
        }
    }
    let mut get_selected = Url::parse("http://router/api/graphql/x").unwrap();
    get_selected
        .query_pairs_mut()
        .append_pair(
            "query",
            "query Lookup { product(id: \"p1\") { id } } \
             subscription Events { productChanged(id: \"p1\") { id } }",
        )
        .append_pair("operationName", "Events");
    for (case, path) in [
        (
            "GET operationName selecting the subscription",
            "/api/graphql",
        ),
        (
            "GET sub-path operationName selecting the subscription",
            get_selected.path(),
        ),
    ] {
        let target = format!("{path}?{}", get_selected.query().unwrap());
        let response = raw_http_within(
            router.address,
            "GET",
            &target,
            &[("accept", "text/event-stream")],
            None,
            HTTP_STREAM_PROBE,
        )
        .unwrap_or_else(|error| panic!("{case}: expected a finite refusal: {error}"));
        assert_http_subscription_refused(case, &response);
    }
    assert_eq!(
        products.opens(),
        opens_before,
        "no sub-path or GET subscription may open an upstream subscription"
    );

    // Every operation the request could select is checked, so neither the
    // first-operation default nor an operation name can reach a stream.
    let mixed = "subscription Events { productChanged(id: \"p1\") { id } } \
                 query Lookup { product(id: \"p1\") { id } }";
    for (case, operation_name) in [
        ("mixed document without operationName", Value::Null),
        ("mixed document selecting the subscription", json!("Events")),
    ] {
        let body =
            serde_json::to_vec(&json!({"query": mixed, "operationName": operation_name})).unwrap();
        let response = raw_http_within(
            router.address,
            "POST",
            "/api/graphql",
            &[("accept", "text/event-stream")],
            Some(&body),
            HTTP_STREAM_PROBE,
        )
        .unwrap_or_else(|error| panic!("{case}: expected a finite refusal: {error}"));
        assert_http_subscription_refused(case, &response);
    }
    // The pinned Hive does not accept batched bodies; a batched subscription is
    // rejected without opening a stream.
    let batched = serde_json::to_vec(&json!([public.clone()])).unwrap();
    let response = raw_http_within(
        router.address,
        "POST",
        "/api/graphql",
        &[("accept", "text/event-stream")],
        Some(&batched),
        HTTP_STREAM_PROBE,
    )
    .expect("a batched subscription must not open a stream");
    assert!(
        !String::from_utf8_lossy(&response.body).contains("productChanged"),
        "a batched subscription must not deliver events"
    );
    assert_eq!(
        products.opens(),
        opens_before,
        "no refused request may open an upstream subscription"
    );

    // Queries and mutations keep working over HTTP, including with a
    // streaming-capable Accept header, GET, and a mixed document.
    let query = json!({"query": "query { product(id: \"p1\") { id } }"});
    assert_eq!(
        router.graphql_at("/api/graphql", query.clone(), &[])["data"]["product"]["id"],
        "p1"
    );
    assert_eq!(
        router.graphql_at(
            "/api/graphql",
            query,
            &[(
                "accept",
                "application/json, multipart/mixed, text/event-stream"
            )]
        )["data"]["product"]["id"],
        "p1"
    );
    assert_eq!(
        router.graphql_at(
            "/api/graphql",
            json!({"query": mixed, "operationName": "Lookup"}),
            &[]
        )["data"]["product"]["id"],
        "p1"
    );
    assert_eq!(
        router.graphql_at(
            "/api/graphql",
            json!({"query": "mutation { renameProduct(id: \"p1\", name: \"renamed\") { id name } }"}),
            &bearer
        )["data"]["renameProduct"]["name"],
        "renamed"
    );
    let mut get_query = Url::parse("http://router/api/graphql").unwrap();
    get_query
        .query_pairs_mut()
        .append_pair("query", "{ product(id: \"p1\") { id } }");
    let response = raw_http(
        router.address,
        "GET",
        &format!("{}?{}", get_query.path(), get_query.query().unwrap()),
        &[("accept", "application/json")],
        None,
    )
    .expect("GET query response");
    assert_eq!(response.status, 200);
    let value: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(value["data"]["product"]["id"], "p1", "{value}");

    // The trusted private path behind the public WebSocket gateway still
    // serves subscriptions, with the gateway's controls.
    let mut websocket = TestWebSocket::connect_at(router.address, "/api/graphql");
    websocket.connection_init_bearer("product-events");
    websocket.subscribe(
        "gateway",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    assert_eq!(
        websocket.wait_for_operation_message("gateway", "next")["payload"]["data"]["productChanged"]
            ["id"],
        "p1"
    );
    websocket.close();
    let mut anonymous = TestWebSocket::connect_at(router.address, "/api/graphql");
    anonymous.send_json(&json!({"type": "connection_init", "payload": {}}));
    assert_eq!(anonymous.wait_for_close(), 4401);

    router.stop();
}

const HTTP_STREAM_PROBE: Duration = Duration::from_secs(3);

fn assert_http_subscription_refused(case: &str, response: &HttpResponse) {
    assert_http_subscription_refused_with(
        case,
        response,
        "subscriptions are not supported over HTTP; use the graphql-transport-ws WebSocket endpoint",
    );
}

fn assert_http_subscription_refused_with(case: &str, response: &HttpResponse, message: &str) {
    let body = String::from_utf8_lossy(&response.body);
    assert_eq!(response.status, 400, "{case}: {body}");
    let value: Value = serde_json::from_slice(&response.body)
        .unwrap_or_else(|_| panic!("{case}: the refusal must be plain GraphQL JSON: {body}"));
    assert_eq!(
        value["errors"][0]["extensions"]["code"], "SUBSCRIPTIONS_NOT_SUPPORTED",
        "{case}: {value}"
    );
    assert_eq!(value["errors"][0]["message"], message, "{case}: {value}");
    assert!(value.get("data").is_none(), "{case}: {value}");
}

#[test]
fn http_subscription_without_a_gateway_is_refused_without_naming_one() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    // No `subscriptions` configuration, so there is no WebSocket gateway.
    let mut router = TestRouter::spawn_static(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
    );
    router.wait_until_ready();

    let body = serde_json::to_vec(&json!({
        "query": "subscription { productChanged(id: \"p1\") { id name } }"
    }))
    .unwrap();
    let opens_before = products.opens();
    for accept in [
        "text/event-stream",
        "multipart/mixed",
        "application/json",
        "application/json, text/event-stream",
    ] {
        let case = format!("no gateway, {accept}");
        let response = raw_http_within(
            router.address,
            "POST",
            "/api/graphql",
            &[("accept", accept)],
            Some(&body),
            HTTP_STREAM_PROBE,
        )
        .unwrap_or_else(|error| panic!("{case}: expected a finite refusal: {error}"));
        assert_http_subscription_refused_with(
            &case,
            &response,
            "subscriptions are not enabled on this router",
        );
    }
    assert_eq!(products.opens(), opens_before);
    assert_eq!(
        router.graphql_at(
            "/api/graphql",
            json!({"query": "query { product(id: \"p1\") { id } }"}),
            &[]
        )["data"]["product"]["id"],
        "p1"
    );
    router.stop();
}

#[test]
fn authenticated_quiet_subscription_complete_releases_upstream_before_next_event() {
    assert_quiet_subscription_cancellation(false, false);
}

#[test]
fn authenticated_quiet_subscription_socket_close_releases_upstream_before_next_event() {
    assert_quiet_subscription_cancellation(true, false);
}

#[test]
fn authenticated_quiet_cancellation_preserves_sibling_and_reuses_public_operation_id() {
    for close_socket in [false, true] {
        assert_quiet_subscription_cancellation(close_socket, true);
    }
}

fn assert_internal_error(errors: &Value) {
    let expected = json!([{
        "message": "Internal server error",
        "extensions": {"code": "INTERNAL_SERVER_ERROR"}
    }]);
    assert_eq!(errors, &expected);
}

#[test]
fn panics_in_host_code_are_contained_to_their_operation() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let mut operations = authenticated_product_operations(false);
    operations[0].authorization = AuthorizationRequirement::AllScopes {
        scopes: vec![scope("products.{id}.read")],
    };
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        operations,
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();
    let read = "query { product(id: \"p1\") { name } }";

    // One HTTP connection serves every request.
    let mut stream = TcpStream::connect(router.address).unwrap();
    stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    let body = json!({"query": read}).to_string();
    let mut send = |token: &str| {
        write!(
            stream,
            "POST /api/graphql HTTP/1.1\r\nHost: router\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let (head, mut body) = read_head_and_body(&mut stream).expect("the connection stays open");
        read_http_body(&mut stream, &head, &mut body).unwrap();
        (head, serde_json::from_slice::<Value>(&body).unwrap())
    };
    for token in ["panicking", "panicking-scope"] {
        let (head, response) = send(token);
        assert!(head.starts_with("HTTP/1.1 500"), "{head}");
        assert_internal_error(&response["errors"]);
        let (head, response) = send("product-p1");
        assert!(head.starts_with("HTTP/1.1 200"), "{head} {response}");
        assert!(response.get("errors").is_none(), "{response}");
    }

    // More failures than a connection has operation slots, beside a
    // subscription that keeps running.
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("panicking-scope");
    let events = "subscription { productChanged(id: \"p1\") { id } }";
    socket.subscribe("live", events);
    wait_until("the subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });
    for id in ["a", "a", "b", "c", "d"] {
        socket.subscribe(id, read);
        let failure = socket.wait_for_operation_failure(id);
        assert_internal_error(&failure["payload"]["errors"]);
    }
    assert_eq!(products.quiet.active_ordinals(), [1]);
    socket.subscribe("a", events);
    wait_until("another subscription to start", || {
        products.quiet.active_ordinals() == [1, 2]
    });
    socket.close();
    wait_until("the subscriptions to end", || {
        products.quiet.active_ordinals().is_empty()
    });

    // More failures than the router has connection slots.
    for _ in 0..3 {
        let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
        socket.send_json(&json!({
            "type": "connection_init",
            "payload": {"authorization": "Bearer panicking"}
        }));
        assert_eq!(socket.wait_for_close(), 1011);
    }
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.close();
    router.stop();
}

fn assert_quiet_subscription_cancellation(close_socket: bool, keep_sibling: bool) {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();
    let query = "subscription { productChanged(id: \"p1\") { id } }";
    let mut first = TestWebSocket::connect_at(router.address, "/api/graphql");
    first.connection_init_bearer("product-events");
    first.subscribe("quiet", query);
    wait_until("quiet authenticated upstream registered", || {
        products.quiet.active.load(Ordering::Acquire) == 1
    });
    assert!(products.saw_bearer_header());
    assert_eq!(products.quiet.started.load(Ordering::Acquire), 1);
    let mut sibling = keep_sibling.then(|| {
        let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
        socket.connection_init_bearer("product-events");
        // Same document, principal and public operation ID, on an independent connection.
        // Neither cancellation nor deduplication may transfer ownership between them.
        socket.subscribe("quiet", query);
        wait_until("independent quiet sibling registered", || {
            products.quiet.active_ordinals() == [1, 2]
        });
        socket
    });
    // No next frame is ever emitted by this fixture. Neither cancellation path
    // can depend on data arriving or on retiring/replacing the selected graph.
    if close_socket {
        first.close();
    } else {
        first.complete("quiet");
    }
    wait_until("quiet upstream released without a source event", || {
        products.quiet.active_ordinals() == if keep_sibling { vec![2] } else { vec![] }
    });
    if !close_socket {
        first.close();
    }
    let mut fresh = TestWebSocket::connect_at(router.address, "/api/graphql");
    fresh.connection_init_bearer("product-events-refreshed");
    fresh.subscribe("quiet", query);
    wait_until(
        "fresh authentication owns exactly one quiet subscription",
        || {
            products.quiet.active_ordinals() == if keep_sibling { vec![2, 3] } else { vec![2] }
                && products.quiet.started.load(Ordering::Acquire)
                    == if keep_sibling { 3 } else { 2 }
        },
    );
    assert!(products.quiet.saw_refreshed_bearer.load(Ordering::Acquire));
    fresh.complete("quiet");
    wait_until("fresh quiet upstream released", || {
        products.quiet.active_ordinals() == if keep_sibling { vec![2] } else { vec![] }
    });
    fresh.close();
    if let Some(socket) = sibling.as_mut() {
        socket.close();
        wait_until("quiet sibling retains its own close lifecycle", || {
            products.quiet.active_ordinals().is_empty()
        });
    }
    assert_eq!(products.quiet.active.load(Ordering::Acquire), 0);
    router.stop();
}

#[test]
fn authenticated_polling_reloads_graph_and_policy_as_one_subscription_snapshot() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions_polling(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();

    let mut selected_v1 = TestWebSocket::connect_at(router.address, "/api/graphql");
    selected_v1.connection_init_bearer("product-events");
    selected_v1.subscribe(
        "v1",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    assert_eq!(
        selected_v1.wait_for_operation_message("v1", "next")["payload"]["data"]["productChanged"]["name"],
        "websocket"
    );

    products.quiet.enabled.store(true, Ordering::Release);
    selected_v1.subscribe(
        "quiet-reload",
        "subscription { productChanged(id: \"failure\") { id } }",
    );
    wait_until("quiet upstream registered before reload", || {
        products.quiet.active.load(Ordering::Acquire) == 1
    });

    products_sdl.set(PRODUCTS_V2, "products-sdl-v2", 200);
    // Publish the matching policy descriptor separately. A poll that observes
    // only one side is an incomplete candidate and must retain v1. The poller
    // is serial, so a second SDL fetch after this read means one complete
    // round saw the new SDL with the old descriptor.
    let before_partial = products_sdl.fetches();
    wait_until("a poll round that sees only the new SDL", || {
        products_sdl.fetches() > before_partial + 1
    });
    products_protocol.set(
        protocol_descriptor(
            "products",
            products.endpoint(),
            products_sdl.endpoint(),
            authenticated_product_operations(true),
        ),
        "products-protocol-v2",
        200,
    );

    let replacement = wait_for_graphql(|| {
        router.graphql_at(
            "/api/graphql",
            json!({"query": "query { version }"}),
            &[("authorization", "Bearer product-events")],
        )
    });
    assert_eq!(replacement["data"]["version"], "v2");
    assert!(products_protocol.fetches() >= 2);
    assert!(products_protocol.conditional_fetches() > 0);

    let mut retired = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let reload = selected_v1.next_message();
        assert_eq!(reload["type"], "error", "{reload}");
        assert_eq!(
            reload["payload"][0]["extensions"]["code"],
            "SUBSCRIPTION_SCHEMA_RELOAD"
        );
        retired.insert(reload["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(retired, ["quiet-reload".to_owned(), "v1".to_owned()].into());
    wait_until(
        "reload releases quiet upstream without client complete",
        || products.quiet.active.load(Ordering::Acquire) == 0,
    );
    products.quiet.enabled.store(false, Ordering::Release);
    selected_v1.assert_terminal_error_and_reuse("v1");
    selected_v1.subscribe(
        "stale",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    assert_eq!(
        selected_v1.wait_for_operation_message("stale", "error")["payload"][0]["extensions"]["code"],
        "SERVICE_UNAVAILABLE"
    );
    selected_v1.close();

    let mut selected_v2 = TestWebSocket::connect_at(router.address, "/api/graphql");
    selected_v2.connection_init_bearer("product-events");
    selected_v2.subscribe(
        "v2",
        "subscription { productChangedV2(id: \"p1\") { id name } }",
    );
    assert_eq!(
        selected_v2.wait_for_operation_message("v2", "next")["payload"]["data"]["productChangedV2"]
            ["name"],
        "websocket"
    );
    selected_v2.close();
    router.stop();
}

fn websocket_upgrade_status(address: SocketAddr, path: &str) -> u16 {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))
        .expect("router should accept a loopback TCP connection");
    stream
        .set_read_timeout(Some(TEST_TIMEOUT))
        .expect("WebSocket read timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n\r\n"
    )
    .expect("WebSocket upgrade should be written");
    read_head_and_body(&mut stream)
        .expect("router WebSocket response")
        .0
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        // Malformed fixture values are treated as absent.
        .and_then(|value| value.parse::<u16>().ok())
        .expect("router WebSocket response status")
}

// Keep the address owned across asynchronous schema/protocol requests. A
// released ephemeral port can be claimed by another parallel test before the
// assertion. Occupying it also makes a premature public bind fail, so the
// admission tests must still return their exact composition/authorization error.
fn preparation_listener() -> TcpListener {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("owned preparation listener");
    assert_preparation_listener_owned(&listener);
    listener
}

fn assert_preparation_listener_owned(listener: &TcpListener) {
    let address = listener.local_addr().expect("owned public address");
    let error = TcpListener::bind(address).expect_err("fixture must retain the public address");
    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
}

#[test]
fn public_preparation_accepts_a_valid_complete_candidate_without_binding() {
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let public_listener = preparation_listener();
    let public_address = public_listener.local_addr().expect("owned public address");
    let prepared = ntex::rt::System::build()
        .name("graphql-orm-router-valid-static-candidate")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            RouterConfig::new(public_address)
                .allow_anonymous_development(true)
                .with_subgraph(
                    StaticSubgraph::new(
                        "products",
                        "http://127.0.0.1:1/graphql",
                        products_sdl.endpoint(),
                    )
                    .with_schema_header("authorization", "Bearer schema-secret"),
                )
                .with_subgraph(
                    StaticSubgraph::new(
                        "reviews",
                        "http://127.0.0.1:2/graphql",
                        reviews_sdl.endpoint(),
                    )
                    .with_schema_header("authorization", "Bearer schema-secret"),
                )
                .prepare()
                .await
                .expect("valid preparation must succeed even while the public address is occupied")
        });
    assert!(prepared.is_ready());
    assert_preparation_listener_owned(&public_listener);
}

#[test]
fn public_preparation_rejects_an_invalid_complete_candidate_without_binding() {
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let conflicting_sdl = LoopbackSdl::start(CONFLICTING_REVIEWS);
    let public_listener = preparation_listener();
    let public_address = public_listener.local_addr().expect("owned public address");
    let result = ntex::rt::System::build()
        .name("graphql-orm-router-invalid-static-candidate")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            RouterConfig::new(public_address)
                .allow_anonymous_development(true)
                .with_subgraph(
                    StaticSubgraph::new(
                        "products",
                        "http://127.0.0.1:1/graphql",
                        products_sdl.endpoint(),
                    )
                    .with_schema_header("authorization", "Bearer schema-secret"),
                )
                .with_subgraph(
                    StaticSubgraph::new(
                        "reviews",
                        "http://127.0.0.1:2/graphql",
                        conflicting_sdl.endpoint(),
                    )
                    .with_schema_header("authorization", "Bearer schema-secret"),
                )
                .prepare()
                .await
        });
    let error = match result {
        Ok(_) => panic!("conflicting complete candidate must fail"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), RouterErrorKind::Composition);
    assert_preparation_listener_owned(&public_listener);
}

#[test]
fn authenticated_preparation_rejects_stale_policy_metadata_without_binding() {
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        "http://127.0.0.1:1/graphql".to_owned(),
        products_sdl.endpoint(),
        vec![OperationDescriptor {
            root_type: RootOperationType::Query,
            field_name: "product".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization: AuthorizationRequirement::Authenticated,
        }],
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        "http://127.0.0.1:2/graphql".to_owned(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let public_listener = preparation_listener();
    let public_address = public_listener.local_addr().expect("owned public address");
    let result = ntex::rt::System::build()
        .name("graphql-orm-router-invalid-auth-metadata")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            RouterConfig::new(public_address)
                .with_authentication_provider(Arc::new(TestAuthenticationProvider))
                .with_subgraph(
                    StaticSubgraph::new(
                        "products",
                        "http://127.0.0.1:1/graphql",
                        products_sdl.endpoint(),
                    )
                    .with_protocol_url(products_protocol.endpoint())
                    .with_schema_header("authorization", "Bearer schema-secret"),
                )
                .with_subgraph(
                    StaticSubgraph::new(
                        "reviews",
                        "http://127.0.0.1:2/graphql",
                        reviews_sdl.endpoint(),
                    )
                    .with_protocol_url(reviews_protocol.endpoint())
                    .with_schema_header("authorization", "Bearer schema-secret"),
                )
                .prepare()
                .await
        });
    let error = match result {
        Ok(_) => panic!("incomplete authorization metadata must fail"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), RouterErrorKind::AuthorizationMetadata);
    assert_preparation_listener_owned(&public_listener);
}

#[test]
fn burst_subscription_is_complete_or_terminally_reports_continuity_loss() {
    assert_burst_continuity(false);
}

#[test]
fn burst_loss_notifies_a_quiet_tail_without_waiting_for_another_source_frame() {
    assert_burst_continuity(true);
}

#[test]
fn operation_scoped_upstream_loss_leaves_other_subscribers_and_siblings_open() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    // Keep the production buffer ratio where broadcast_capacity (2) lags
    // while WsSubgraphExecutor's subgraph_buffer_capacity (4096) holds the
    // full 1000-frame padded burst without unattributed executor drops,
    // exercising Hive's REQUEST_IDENTIFIERS-scoped loss hook end-to-end.
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[(WS_SUBGRAPH_BUFFER_CAPACITY_ENV, "4096")],
    );
    router.wait_until_ready();

    let mut affected = TestWebSocket::connect_at(router.address, "/api/graphql");
    affected.connection_init_bearer("product-events");
    let mut unaffected = TestWebSocket::connect_at(router.address, "/api/graphql");
    unaffected.connection_init_bearer("product-events-refreshed");

    // Start a healthy subscription on the unrelated subscriber AND a healthy
    // sibling subscription on the affected subscriber's own WebSocket.
    unaffected.subscribe(
        "steady-other",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let first_other = unaffected.wait_for_operation_message("steady-other", "next");
    assert_eq!(
        first_other["payload"]["data"]["productChanged"]["name"],
        "websocket"
    );

    // First verify that losing one operation's upstream subgraph connection
    // terminates that operation while leaving both sockets and the unrelated
    // subscriber open.
    affected.subscribe(
        "upstream-fail",
        "subscription { productChanged(id: \"failure\") { id name } }",
    );
    let upstream_failure = affected.wait_for_operation_failure("upstream-fail");
    assert_eq!(
        upstream_failure["id"], "upstream-fail",
        "{upstream_failure}"
    );

    // Start a healthy sibling subscription on the affected subscriber's own
    // WebSocket after `upstream-fail` finishes so it has a fresh upstream
    // connection before the burst.
    affected.subscribe(
        "steady-sibling",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let first_sibling = affected.wait_for_operation_message("steady-sibling", "next");
    assert_eq!(
        first_sibling["payload"]["data"]["productChanged"]["name"],
        "websocket"
    );

    // Now trigger a coalesced 1000-frame unpadded burst with a quiet tail only
    // on "burst" while the client actively drains its public socket. Writing
    // the burst in one TCP write overflows Hive's broadcast_capacity (2) inside
    // RequestTaskScope while keeping the 4096-slot subgraph buffer and public
    // socket write buffer well below capacity, so same-socket "steady-sibling"
    // must remain completely unaffected.
    products.quiet.burst.store(true, Ordering::Release);
    products
        .quiet
        .burst_quiet_tail
        .store(true, Ordering::Release);
    affected.subscribe(
        "burst",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    loop {
        let message = affected.next_message();
        assert_eq!(
            message["id"], "burst",
            "same-socket sibling must remain isolated from operation-scoped lag: {message}"
        );
        match message["type"].as_str().unwrap() {
            "next" => continue,
            "error" => {
                assert_eq!(
                    message["payload"],
                    json!([{
                        "message": "Subscription continuity lost; resubscribe and refetch",
                        "extensions": {"code": "SUBSCRIPTION_CONTINUITY_LOST"}
                    }])
                );
                break;
            }
            _ => panic!("unexpected frame for burst operation: {message}"),
        }
    }
    products.quiet.burst.store(false, Ordering::Release);
    products
        .quiet
        .burst_quiet_tail
        .store(false, Ordering::Release);

    // The unrelated subscriber's WebSocket stays open, receives no
    // SUBSCRIPTION_CONTINUITY_LOST for "steady-other", and admits a new
    // subscription immediately without tripping the 1-second admission gate.
    unaffected.subscribe(
        "fresh-after-loss",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let fresh_other = unaffected.next_message();
    assert_eq!(
        fresh_other["id"], "fresh-after-loss",
        "unrelated subscriber received unexpected frame before fresh subscription: {fresh_other}"
    );
    assert_eq!(
        fresh_other["type"], "next",
        "new subscription on unrelated connection must not be gated: {fresh_other}"
    );
    // max_operations_per_connection is 2: hitting the limit on a 3rd operation
    // proves "steady-other" is still active alongside "fresh-after-loss".
    unaffected.subscribe(
        "over-limit",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let over_limit_other = unaffected.next_message();
    assert_eq!(over_limit_other["id"], "over-limit", "{over_limit_other}");
    assert_eq!(
        over_limit_other["type"], "error",
        "steady-other must still occupy slot 1 of 2: {over_limit_other}"
    );
    assert_eq!(
        over_limit_other["payload"][0]["extensions"]["code"], "SUBSCRIPTION_LIMIT_EXCEEDED",
        "{over_limit_other}"
    );
    // The gateway measures an operation against the graph before it looks for a
    // free slot, so this one never reaches Hive.
    let fields = (0..600)
        .map(|index| format!("a{index}: id "))
        .collect::<String>();
    unaffected.subscribe(
        "too-many-fields",
        &format!("subscription {{ productChanged(id: \"p1\") {{ {fields} }} }}"),
    );
    let refused = unaffected.next_message();
    assert_eq!(refused["id"], "too-many-fields", "{refused}");
    assert_eq!(
        refused["payload"][0]["extensions"]["code"], "OPERATION_LIMIT_EXCEEDED",
        "{refused}"
    );

    // The affected subscriber's WebSocket stays open, admits a replacement
    // subscription immediately (no global 1-second admission gate), and still
    // holds "steady-sibling" active in slot 1 of 2.
    affected.subscribe(
        "replacement",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let replacement = affected.next_message();
    assert_eq!(
        replacement["id"], "replacement",
        "steady-sibling must remain quiet and unaffected: {replacement}"
    );
    assert_eq!(
        replacement["type"], "next",
        "affected socket must stay open and admit a replacement subscription: {replacement}"
    );
    affected.subscribe(
        "over-limit-affected",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let over_limit_affected = affected.next_message();
    assert_eq!(
        over_limit_affected["id"], "over-limit-affected",
        "{over_limit_affected}"
    );
    assert_eq!(
        over_limit_affected["type"], "error",
        "steady-sibling must still occupy slot 1 of 2 on the affected socket: {over_limit_affected}"
    );
    assert_eq!(
        over_limit_affected["payload"][0]["extensions"]["code"], "SUBSCRIPTION_LIMIT_EXCEEDED",
        "{over_limit_affected}"
    );
}

#[test]
fn scope_template_subscription_at_byte_boundary_preserves_projection_and_continuity_binding() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));

    let query = "subscription Events($Id: ID!) { productChanged(id: $Id) { id name } }";
    let frame_budget = INTERNAL_FRAME_BYTES;

    // 1. Non-persisted mode at the exact 64 KiB frame boundary (zero bytes
    //    spare after rewriting `id` to `"1"` and injecting the required `Id`
    //    authorization projection).
    {
        let mut router = TestRouter::spawn_authenticated_mode_with_env(
            "auth-subscriptions",
            products.endpoint(),
            reviews.endpoint(),
            products_sdl.endpoint(),
            reviews_sdl.endpoint(),
            products_protocol.endpoint(),
            reviews_protocol.endpoint(),
            &[(WS_SUBGRAPH_BUFFER_CAPACITY_ENV, "4096")],
        );
        router.wait_until_ready();

        let template_internal = json!({
            "id": "1",
            "type": "subscribe",
            "payload": {
                "query": query,
                "variables": {"Id": "p1", "Unused": ""},
                "extensions": {
                    INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION: {"Id": "p1"}
                }
            }
        });
        let pad_len = frame_budget - template_internal.to_string().len();
        assert!(
            pad_len > 1024,
            "padding should be large enough to avoid projection"
        );
        let public_message = json!({
            "id": "boundary-sub",
            "type": "subscribe",
            "payload": {
                "query": query,
                "variables": {"Id": "p1", "Unused": "x".repeat(pad_len)}
            }
        });
        assert!(
            public_message.to_string().len() <= frame_budget,
            "public frame must fit within the 64 KiB public WebSocket cap"
        );

        let mut unaffected = TestWebSocket::connect_at(router.address, "/api/graphql");
        unaffected.connection_init_bearer("product-events-refreshed");
        unaffected.subscribe(
            "steady-other",
            "subscription { productChanged(id: \"p1\") { id name } }",
        );
        assert_eq!(
            unaffected.wait_for_operation_message("steady-other", "next")["payload"]["data"]["productChanged"]
                ["id"],
            "p1"
        );

        let mut boundary = TestWebSocket::connect_at(router.address, "/api/graphql");
        boundary.connection_init_bearer("product-events");
        // First prove the exact-boundary scope-template subscription passes
        // authorization (`Id: "p1"` projection preserved) and streams events.
        boundary.send_json(&public_message);
        let streamed = boundary.next_message();
        assert_eq!(streamed["id"], "boundary-sub", "{streamed}");
        assert_eq!(
            streamed["type"], "next",
            "exact-boundary scope-template subscription must be authorized: {streamed}"
        );
        assert_eq!(
            streamed["payload"]["data"]["productChanged"]["id"], "p1",
            "{streamed}"
        );
        boundary.send_json(&json!({"id": "boundary-sub", "type": "complete"}));

        // Now trigger an operation-scoped broadcast-lag burst on a second
        // exact-boundary subscription (rewritten internal id `"2"`, exact same
        // 64 KiB frame byte count) to verify it also carries an active
        // out-of-band continuity binding without tripping the global epoch.
        products.quiet.burst.store(true, Ordering::Release);
        products
            .quiet
            .burst_quiet_tail
            .store(true, Ordering::Release);

        let mut burst_message = public_message.clone();
        burst_message["id"] = json!("boundary-burst");
        boundary.send_json(&burst_message);

        loop {
            let message = boundary.next_message();
            if message["id"] == "boundary-sub" {
                continue;
            }
            assert_eq!(message["id"], "boundary-burst", "{message}");
            match message["type"].as_str().unwrap() {
                "next" => {
                    assert_eq!(
                        message["payload"]["data"]["productChanged"]["id"], "p1",
                        "{message}"
                    );
                }
                "error" => {
                    assert_eq!(
                        message["payload"][0]["extensions"]["code"], "SUBSCRIPTION_CONTINUITY_LOST",
                        "{message}"
                    );
                    break;
                }
                other => panic!("unexpected frame type {other}: {message}"),
            }
        }
        products.quiet.burst.store(false, Ordering::Release);
        products
            .quiet
            .burst_quiet_tail
            .store(false, Ordering::Release);

        // Unrelated subscriber stays open and admits immediately (proving the
        // exact-boundary subscription had an operation-scoped continuity
        // binding and did not fall through to the global epoch).
        unaffected.subscribe(
            "fresh-other",
            "subscription { productChanged(id: \"p1\") { id name } }",
        );
        let fresh = unaffected.next_message();
        assert_eq!(fresh["id"], "fresh-other", "{fresh}");
        assert_eq!(fresh["type"], "next", "{fresh}");
        boundary.close();
        unaffected.close();
    }

    // 2. Persisted mode at the exact INTERNAL_FRAME_BYTES (64 KiB) boundary.
    {
        let temp = TemporaryConfig::new();
        let manifest = temp.directory.join("manifest.json");
        let doc_hash = {
            use sha2::Digest as _;
            format!("{:x}", sha2::Sha256::digest(query.as_bytes()))
        };
        let docs = std::collections::BTreeMap::from([(doc_hash.clone(), query)]);
        fs::write(&manifest, serde_json::to_vec(&docs).unwrap()).unwrap();

        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "router_child_entrypoint", "--nocapture"])
            .env(CHILD_ENV, "auth-subscriptions")
            .env("TMPDIR", &temp.directory)
            .env(PRODUCTS_ENDPOINT_ENV, products.endpoint())
            .env(REVIEWS_ENDPOINT_ENV, reviews.endpoint())
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl.endpoint())
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl.endpoint())
            .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol.endpoint())
            .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol.endpoint())
            .env("PERSISTED_MANIFEST", &manifest)
            .env("PERSISTED_STRICT", "true")
            .env(WS_SUBGRAPH_BUFFER_CAPACITY_ENV, "4096");
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut router = TestRouter::from_child(child, false).0;
        router.wait_until_ready();

        let template_internal = json!({
            "id": "1",
            "type": "subscribe",
            "payload": {
                "documentId": doc_hash,
                "query": query,
                "variables": {"Id": "p1", "Unused": ""},
                "extensions": {
                    "persistedQuery": {"version": 1, "sha256Hash": doc_hash},
                    INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION: {"Id": "p1"}
                }
            }
        });
        let pad_len = frame_budget - template_internal.to_string().len();

        let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
        socket.connection_init_bearer("product-events");
        socket.send_json(&json!({
            "id": "persisted-boundary",
            "type": "subscribe",
            "payload": {
                "documentId": doc_hash,
                "variables": {"Id": "p1", "Unused": "x".repeat(pad_len)}
            }
        }));
        let next = socket.next_message();
        assert_eq!(next["id"], "persisted-boundary", "{next}");
        assert_eq!(
            next["type"], "next",
            "exact-boundary persisted scope-template subscription must be admitted and authorized: {next}"
        );
        assert_eq!(
            next["payload"]["data"]["productChanged"]["id"], "p1",
            "{next}"
        );

        // One byte over the 64 KiB internal frame budget is still refused.
        socket.send_json(&json!({
            "id": "persisted-over",
            "type": "subscribe",
            "payload": {
                "documentId": doc_hash,
                "variables": {"Id": "p1", "Unused": "x".repeat(pad_len + 1)}
            }
        }));
        let over = socket.wait_for_operation_message("persisted-over", "error");
        assert_eq!(
            over["payload"][0]["extensions"]["code"], "REQUEST_TOO_LARGE",
            "{over}"
        );
        socket.close();
    }
}

#[test]
fn pipelined_subscribe_and_complete_cancels_queued_operation_without_emitting() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();

    // `auth-subscriptions` sets `max_operations_per_connection = 2`, so any
    // orphaned slot for B immediately surfaces as `SUBSCRIPTION_LIMIT_EXCEEDED`
    // when C subscribes alongside A.
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-events");
    let query = "subscription { productChanged(id: \"p1\") { id name } }";

    for iteration in 0..50 {
        let id_a = format!("a-{iteration}");
        let id_b = format!("b-{iteration}");
        let id_c = format!("c-{iteration}");
        let id_barrier = format!("barrier-{iteration}");

        // Deliver `subscribe A`, `subscribe B`, and `complete B` in one TCP
        // write so B queues at the per-connection subscribe gate while
        // `complete B` arrives concurrently.
        socket.send_json_batch(&[
            json!({"id": id_a, "type": "subscribe", "payload": {"query": query}}),
            json!({"id": id_b, "type": "subscribe", "payload": {"query": query}}),
            json!({"id": id_b, "type": "complete"}),
        ]);

        let first_a = socket.next_message();
        assert_ne!(
            first_a["id"], id_b,
            "iteration {iteration}: completed operation B must never emit: {first_a}"
        );
        assert_eq!(first_a["id"], id_a, "iteration {iteration}: {first_a}");
        assert_eq!(first_a["type"], "next", "iteration {iteration}: {first_a}");

        // Slot 2 of 2 must still be free for C.
        socket.subscribe(&id_c, query);
        let first_c = loop {
            let message = socket.next_message();
            assert_ne!(
                message["id"], id_b,
                "iteration {iteration}: completed operation B must never emit: {message}"
            );
            if message["id"] == id_c {
                break message;
            }
        };
        assert_eq!(
            first_c["type"], "next",
            "iteration {iteration}: B must not hold an operation slot after complete: {first_c}"
        );

        // Tear down A and C and flush through a one-shot query barrier to prove
        // no late frame for B ever arrives.
        socket.send_json_batch(&[
            json!({"id": id_a, "type": "complete"}),
            json!({"id": id_c, "type": "complete"}),
            json!({
                "id": id_barrier,
                "type": "subscribe",
                "payload": {"query": "query { product(id: \"p1\") { id } }"}
            }),
        ]);
        loop {
            let message = socket.next_message();
            assert_ne!(
                message["id"], id_b,
                "iteration {iteration}: late frame emitted for completed operation B: {message}"
            );
            if message["id"] == id_barrier && message["type"] == "complete" {
                break;
            }
        }
    }

    socket.close();
}

#[test]
fn public_listener_ignores_and_strips_internal_connection_token_header() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();

    // 1. Public GraphQL HTTP query with spoofed `x-graphql-orm-router-connection`
    //    succeeds normally, ignores the header, and never forwards it to subgraphs.
    let query_response = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id name } }"}),
        &[
            ("authorization", "Bearer product-p1"),
            (
                "x-graphql-orm-router-connection",
                "spoofed-connection-token",
            ),
        ],
    );
    assert_eq!(query_response["data"]["product"]["id"], "p1");
    assert!(
        !products.saw_internal_connection_header(),
        "public listener must never forward x-graphql-orm-router-connection to subgraphs"
    );

    // 2. Public HTTP subscription carrying spoofed internal headers is still
    //    refused with SUBSCRIPTIONS_NOT_SUPPORTED (never treated as trusted).
    let (status, body) = router.graphql_response_at(
        "/api/graphql",
        json!({"query": "subscription { productChanged(id: \"p1\") { id } }"}),
        &[
            ("authorization", "Bearer product-events"),
            (
                "x-graphql-orm-router-connection",
                "spoofed-connection-token",
            ),
            ("x-graphql-orm-router-internal", "spoofed-secret"),
        ],
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        body["errors"][0]["extensions"]["code"], "SUBSCRIPTIONS_NOT_SUPPORTED",
        "{body}"
    );

    // 3. Public WebSocket upgrade carrying a spoofed connection token header
    //    ignores it, establishes its own private bridge token, streams normally,
    //    and never forwards the header to subgraphs.
    let mut stream = TcpStream::connect_timeout(&router.address, Duration::from_secs(2)).unwrap();
    stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
    write!(
        stream,
        "GET /api/graphql HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\nx-graphql-orm-router-connection: spoofed-ws-token\r\n\r\n",
        router.address
    )
    .unwrap();
    let (head, body) = read_head_and_body(&mut stream).unwrap();
    assert!(body.is_empty(), "{head}");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    let mut socket = TestWebSocket { stream };
    socket.connection_init_bearer("product-events");
    socket.subscribe(
        "ws-sub",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let next = socket.wait_for_operation_message("ws-sub", "next");
    assert_eq!(next["payload"]["data"]["productChanged"]["id"], "p1");
    assert!(
        !products.saw_internal_connection_header(),
        "WebSocket upgrade must never forward x-graphql-orm-router-connection to subgraphs"
    );
    socket.close();
}

fn assert_burst_continuity(quiet_tail: bool) {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.burst.store(true, Ordering::Release);
    products
        .quiet
        .burst_quiet_tail
        .store(quiet_tail, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    let mut other = TestWebSocket::connect_at(router.address, "/api/graphql");
    other.connection_init();
    socket.subscribe("query", "query { product(id: \"slow\") { id } }");
    other.subscribe(
        "mutation",
        "mutation { renameProduct(id: \"slow\", name: \"updated\") { id name } }",
    );
    products.slow_gate.wait_for_started_count(2);
    socket.subscribe(
        "burst",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    let mut received = Vec::new();
    loop {
        let message = socket.next_message();
        assert_eq!(message["id"], "burst", "{message}");
        match message["type"].as_str().unwrap() {
            "next" => received.push(
                message["payload"]["data"]["productChanged"]["name"]
                    .as_str()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap(),
            ),
            "complete" => {
                assert!(!quiet_tail, "a quiet source cannot complete");
                assert_eq!(received, (0..1000).collect::<Vec<_>>(), "silent loss");
                break;
            }
            "error" => {
                assert_eq!(
                    message["payload"],
                    json!([{
                        "message": "Subscription continuity lost; resubscribe and refetch",
                        "extensions": {"code": "SUBSCRIPTION_CONTINUITY_LOST"}
                    }])
                );
                break;
            }
            _ => panic!("unexpected frame: {message}"),
        }
    }
    products.release_slow_request();
    for (connection, id) in [(&mut socket, "query"), (&mut other, "mutation")] {
        let result = connection.next_message();
        assert_eq!(result["id"], id, "{result}");
        assert_eq!(
            result["type"], "next",
            "unrelated one-shot was terminated: {result}"
        );
        assert!(result["payload"].get("errors").is_none(), "{result}");
        let complete = connection.next_message();
        assert_eq!(complete["id"], id, "{complete}");
        assert_eq!(complete["type"], "complete", "{complete}");
    }
    // A new query must proceed even while subscription admission is cooling
    // down, and no late burst frames may appear before it.
    socket.subscribe("barrier", "query { product(id: \"p1\") { id } }");
    let barrier = socket.next_message();
    assert_eq!(barrier["id"], "barrier", "late burst frame: {barrier}");
    assert_eq!(barrier["type"], "next", "{barrier}");
}

/// Minimal deterministic client for the public `graphql-transport-ws`
/// endpoint. Keeping it in the fixture avoids coupling the crate to a second
/// production WebSocket stack just for a loopback regression test.
struct TestWebSocket {
    stream: TcpStream,
}

impl TestWebSocket {
    #[track_caller]
    fn connect_at(address: SocketAddr, path: &str) -> Self {
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))
            .expect("router WebSocket should accept a loopback connection");
        stream
            .set_read_timeout(Some(TEST_TIMEOUT))
            .expect("WebSocket read timeout");
        stream
            .set_write_timeout(Some(TEST_TIMEOUT))
            .expect("WebSocket write timeout");
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n\r\n"
        )
        .expect("WebSocket upgrade should be written");

        let (head, body) = read_head_and_body(&mut stream).expect("router WebSocket upgrade");
        assert!(
            body.is_empty(),
            "WebSocket upgrade must not contain a response body"
        );
        let status = head
            .split("\r\n")
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            // Malformed fixture values are treated as absent.
            .and_then(|value| value.parse::<u16>().ok());
        assert_eq!(status, Some(101), "WebSocket upgrade response: {head}");
        assert!(
            head.lines().any(|line| {
                line.split_once(':').is_some_and(|(name, value)| {
                    name.eq_ignore_ascii_case("sec-websocket-protocol")
                        && value.trim().eq_ignore_ascii_case("graphql-transport-ws")
                })
            }),
            "router must negotiate graphql-transport-ws: {head}"
        );

        Self { stream }
    }

    fn connection_init(&mut self) {
        self.connection_init_bearer("product-events");
    }

    fn connection_init_bearer(&mut self, token: &str) {
        self.send_json(&json!({
            "type": "connection_init",
            "payload": {"authorization": format!("Bearer {token}")}
        }));
        let ack = self.next_message();
        assert_eq!(ack["type"], "connection_ack", "{ack}");
    }

    fn subscribe(&mut self, id: &str, query: &str) {
        self.send_json(&json!({
            "id": id,
            "type": "subscribe",
            "payload": {"query": query}
        }));
    }

    fn subscribe_with_variables(&mut self, id: &str, query: &str, variables: Value) {
        self.send_json(&json!({
            "id": id,
            "type": "subscribe",
            "payload": {"query": query, "variables": variables}
        }));
    }

    fn subscribe_with_variables_and_extensions(
        &mut self,
        id: &str,
        query: &str,
        variables: Value,
        extensions: Value,
    ) {
        self.send_json(&json!({
            "id": id,
            "type": "subscribe",
            "payload": {
                "query": query,
                "variables": variables,
                "extensions": extensions
            }
        }));
    }

    fn complete(&mut self, id: &str) {
        self.send_json(&json!({"id": id, "type": "complete"}));
    }

    fn wait_for_operation_message(&mut self, id: &str, message_type: &str) -> Value {
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            assert!(
                Instant::now() < deadline,
                "did not receive {message_type} for WebSocket operation {id} within {TEST_TIMEOUT:?}"
            );
            let message = self.next_message();
            if message["id"] == id && message["type"] == message_type {
                return message;
            }
        }
    }

    // A second subscribe traverses the same ordered bridge after the reload.
    // Read the very next frame: a trailing complete must fail, not be skipped by
    // wait_for_operation_message. Reusing the ID also proves error cleanup.
    fn assert_terminal_error_and_reuse(&mut self, id: &str) {
        for _ in 0..2 {
            self.subscribe(id, "subscription { productChanged(id: \"p1\") { id } }");
            let message = self.next_message();
            assert_eq!(message["id"], id, "{message}");
            assert_eq!(
                message["type"], "error",
                "no complete may follow error: {message}"
            );
            assert_eq!(
                message["payload"][0]["extensions"]["code"],
                "SERVICE_UNAVAILABLE"
            );
        }
    }

    fn wait_for_operation_failure(&mut self, id: &str) -> Value {
        let deadline = Instant::now() + TEST_TIMEOUT;
        let mut failure = None;
        loop {
            assert!(
                Instant::now() < deadline,
                "did not receive a terminal failure for WebSocket operation {id} within {TEST_TIMEOUT:?}"
            );
            let message = self.next_message();
            if message["id"] != id {
                continue;
            }
            match message["type"].as_str() {
                Some("error") => return message,
                Some("next") if message["payload"].get("errors").is_some() => {
                    failure = Some(message);
                }
                Some("complete") => {
                    return failure.expect("failed operation must report an error before complete");
                }
                _ => {}
            }
        }
    }

    /// Completes the closing handshake: sends a Close frame, then waits for
    /// the router's Close reply or the end of the stream. The router releases
    /// the connection's admission capacity before it replies, so an upgrade
    /// sent after this returns never races the router's handling of this
    /// close. Without the wait, a reconnect at the connection limit could
    /// reach the router first and be refused with `503` (#713).
    fn close(&mut self) {
        if write_websocket_frame(&mut self.stream, 0x8, &[]).is_err() {
            // The router has already closed the stream.
            return;
        }
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            match read_websocket_frame_before(&mut self.stream, deadline) {
                Ok((0x8, _)) => return,
                Ok(_) => {}
                Err(error) => {
                    assert_ne!(
                        error.kind(),
                        io::ErrorKind::TimedOut,
                        "router did not answer the WebSocket close"
                    );
                    // The router ended the stream.
                    return;
                }
            }
        }
    }

    fn send_json(&mut self, value: &Value) {
        let bytes = serde_json::to_vec(value).expect("WebSocket JSON should serialize");
        write_websocket_frame(&mut self.stream, 0x1, &bytes)
            .expect("WebSocket client frame should be written");
    }

    fn send_json_batch(&mut self, values: &[Value]) {
        let mut buffer = Vec::new();
        for value in values {
            let bytes = serde_json::to_vec(value).expect("WebSocket JSON should serialize");
            encode_websocket_frame(&mut buffer, 0x1, &bytes);
        }
        self.stream
            .write_all(&buffer)
            .and_then(|()| self.stream.flush())
            .expect("WebSocket client frame batch should be written");
    }

    fn send_oversized_text_frame(&mut self) {
        let message = json!({
            "id": "oversized",
            "type": "subscribe",
            "payload": {
                "query": "query { product(id: \"p1\") { id } }",
                "extensions": {"padding": "x".repeat(65_536)}
            }
        });
        let bytes =
            serde_json::to_vec(&message).expect("oversized WebSocket JSON should serialize");
        // The peer may already be closing the failed connection.
        let _ = write_websocket_frame(&mut self.stream, 0x1, &bytes);
    }

    fn next_message(&mut self) -> Value {
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            let (opcode, payload) = read_websocket_frame_before(&mut self.stream, deadline)
                .expect("router should send a valid WebSocket frame");
            match opcode {
                0x1 => {
                    return serde_json::from_slice(&payload)
                        .expect("router WebSocket text frame should be GraphQL JSON");
                }
                0x8 => panic!("router closed WebSocket before expected message"),
                0x9 => write_websocket_frame(&mut self.stream, 0xA, &payload)
                    .expect("WebSocket pong should be written"),
                0xA => {}
                other => panic!("unexpected router WebSocket frame opcode {other}"),
            }
        }
    }

    fn wait_for_close(&mut self) -> u16 {
        loop {
            let (opcode, payload) = read_websocket_frame(&mut self.stream)
                .expect("router should send a WebSocket close frame");
            match opcode {
                0x8 if payload.len() >= 2 => {
                    return u16::from_be_bytes([payload[0], payload[1]]);
                }
                0x9 => write_websocket_frame(&mut self.stream, 0xA, &payload)
                    .expect("WebSocket pong should be written"),
                _ => {}
            }
        }
    }

    // Absolute deadline for the new clock controls: repeated upstream frames
    // must not keep resetting a socket timeout when the expiry timer is broken.
    fn wait_for_close_before(&mut self, deadline: Instant) -> u16 {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "router did not close before the deadline"
            );
            self.stream.set_read_timeout(Some(remaining)).unwrap();
            let (opcode, payload) = read_websocket_frame_before(&mut self.stream, deadline)
                .expect("router should close within the bounded expiry window");
            match opcode {
                0x8 if payload.len() >= 2 => {
                    return u16::from_be_bytes([payload[0], payload[1]]);
                }
                0x9 => write_websocket_frame(&mut self.stream, 0xA, &payload)
                    .expect("WebSocket pong should be written"),
                _ => {}
            }
        }
    }

    fn wait_for_disconnect_without_close_code(&mut self, forbidden_code: u16) {
        loop {
            match read_websocket_frame(&mut self.stream) {
                Ok((0x8, payload)) if payload.len() >= 2 => {
                    let code = u16::from_be_bytes([payload[0], payload[1]]);
                    assert_ne!(
                        code, forbidden_code,
                        "a secondary transport task must not mask the primary protocol failure"
                    );
                    return;
                }
                Ok((0x9, payload)) => {
                    // The peer may already be closing the failed connection.
                    let _ = write_websocket_frame(&mut self.stream, 0xA, &payload);
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return;
                }
                Err(error) => {
                    panic!("router did not terminate an oversized WebSocket frame: {error}")
                }
            }
        }
    }
}

fn encode_websocket_frame(buffer: &mut Vec<u8>, opcode: u8, payload: &[u8]) {
    const MASK: [u8; 4] = [0x13, 0x37, 0xC0, 0xDE];
    buffer.push(0x80 | opcode);
    match payload.len() {
        0..=125 => buffer.push(0x80 | payload.len() as u8),
        126..=65_535 => {
            buffer.push(0x80 | 126);
            buffer.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            buffer.push(0x80 | 127);
            buffer.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    buffer.extend_from_slice(&MASK);
    for (index, byte) in payload.iter().enumerate() {
        buffer.push(byte ^ MASK[index % MASK.len()]);
    }
}

fn write_websocket_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut buffer = Vec::with_capacity(payload.len() + 14);
    encode_websocket_frame(&mut buffer, opcode, payload);
    stream.write_all(&buffer)?;
    stream.flush()
}

#[test]
fn websocket_frame_read_retains_partial_bytes_across_poll_timeouts() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let (mut server, _) = listener.accept().unwrap();
    let sender = thread::spawn(move || {
        // Timeouts in either the header or payload must preserve bytes already read.
        for part in [&[0x81][..], &[2][..], b"o", b"k"] {
            server.write_all(part).unwrap();
            // Kept: the gap must outlast the reader's 20 ms poll timeout.
            thread::sleep(Duration::from_millis(100));
        }
    });
    let frame = read_websocket_frame(&mut client);
    sender.join().unwrap();
    assert_eq!(frame.unwrap(), (0x1, b"ok".to_vec()));
}

// A poll timeout means no bytes yet, not EOF. Retry within one absolute
// deadline and retain partial headers/payloads instead of restarting the frame.
fn read_exact_before(
    stream: &mut TcpStream,
    mut bytes: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "WebSocket frame deadline",
            ));
        }
        stream.set_read_timeout(Some(remaining.min(Duration::from_millis(20))))?;
        match stream.read(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "WebSocket closed mid-frame",
                ));
            }
            Ok(count) => bytes = &mut bytes[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn read_websocket_frame(stream: &mut TcpStream) -> io::Result<(u8, Vec<u8>)> {
    read_websocket_frame_before(stream, Instant::now() + TEST_TIMEOUT)
}

fn read_websocket_frame_before(
    stream: &mut TcpStream,
    deadline: Instant,
) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0_u8; 2];
    read_exact_before(stream, &mut header, deadline)?;
    assert!(header[0] & 0x80 != 0, "fragmented test WebSocket frame");
    assert!(header[1] & 0x80 == 0, "router must not mask server frames");
    let opcode = header[0] & 0x0F;
    let length = match header[1] & 0x7F {
        length @ 0..=125 => usize::from(length),
        126 => {
            let mut bytes = [0_u8; 2];
            read_exact_before(stream, &mut bytes, deadline)?;
            usize::from(u16::from_be_bytes(bytes))
        }
        127 => {
            let mut bytes = [0_u8; 8];
            read_exact_before(stream, &mut bytes, deadline)?;
            usize::try_from(u64::from_be_bytes(bytes)).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "WebSocket frame exceeds usize")
            })?
        }
        _ => unreachable!("the WebSocket length discriminator is seven bits"),
    };
    let mut payload = vec![0_u8; length];
    read_exact_before(stream, &mut payload, deadline)?;
    Ok((opcode, payload))
}

#[derive(Clone)]
struct TestRouter {
    address: SocketAddr,
    child: Arc<Mutex<Option<Child>>>,
}

impl TestRouter {
    fn from_child(child: Child, has_admin: bool) -> (Self, Option<SocketAddr>) {
        Self::from_child_with_logs(child, has_admin, None)
    }

    fn from_child_with_logs(
        mut child: Child,
        has_admin: bool,
        logs: Option<std::sync::mpsc::Sender<Value>>,
    ) -> (Self, Option<SocketAddr>) {
        let stdout = child.stdout.take().expect("piped child stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(bound) = line.strip_prefix("WIRE_BOUND ") {
                    // Once startup returns there is no readiness receiver.
                    let _ = sender.send(bound.to_owned());
                } else if let Some(logs) = &logs
                    && let Ok(value) = serde_json::from_str::<Value>(&line)
                    && value["target"] == "graphql_orm_router::subgraph_errors"
                {
                    let _ = logs.send(value);
                }
            }
        });
        let mut router = Self {
            address: SocketAddr::from(([127, 0, 0, 1], 0)),
            child: Arc::new(Mutex::new(Some(child))),
        };
        let mut admin = None;
        let deadline = Instant::now() + TEST_TIMEOUT;
        for _ in 0..if has_admin { 2 } else { 1 } {
            let bound = receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("child must report its owned listener");
            let (kind, address) = bound.split_once(' ').expect("listener report");
            let address = address.parse().expect("bound socket address");
            match kind {
                "public" => router.address = address,
                "admin" => admin = Some(address),
                _ => panic!("unexpected listener kind"),
            }
        }
        assert_ne!(router.address.port(), 0);
        (router, admin)
    }

    fn spawn_static(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
    ) -> Self {
        Self::spawn_static_mode(
            "static",
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
        )
    }

    fn spawn_polling(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
    ) -> Self {
        Self::spawn_static_mode(
            "polling",
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
        )
    }

    fn spawn_static_mode(
        mode: &str,
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
    ) -> Self {
        let child = Self::spawn_static_child(
            mode,
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
            &[],
        );
        Self::from_child(child, false).0
    }

    fn spawn_static_child(
        mode: &str,
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        extra_env: &[(&str, &str)],
    ) -> Child {
        Command::new(env::current_exe().expect("test executable path"))
            .arg("--exact")
            .arg("router_child_entrypoint")
            .arg("--nocapture")
            .envs(extra_env.iter().copied())
            .env(CHILD_ENV, mode)
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl_endpoint)
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            // The graceful child shuts down when the parent closes this pipe.
            .stdin(if mode == "graceful" {
                Stdio::piped()
            } else {
                Stdio::inherit()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("static router child should start")
    }

    fn spawn_static_capturing_stderr(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        extra_env: &[(&str, &str)],
    ) -> (Self, JoinHandle<String>) {
        let mut child = Command::new(env::current_exe().expect("test executable path"))
            .arg("--exact")
            .arg("router_child_entrypoint")
            .arg("--nocapture")
            .envs(extra_env.iter().copied())
            .env(CHILD_ENV, "static")
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl_endpoint)
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("static router child should start");
        let stderr = child.stderr.take().expect("piped child stderr");
        let stderr_reader = thread::spawn(move || {
            let mut text = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut text);
            text
        });
        (Self::from_child(child, false).0, stderr_reader)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_authenticated_subscriptions_capturing_stderr(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
        extra_env: &[(&str, &str)],
    ) -> (Self, JoinHandle<String>) {
        let mut child = Command::new(env::current_exe().expect("test executable path"))
            .envs(extra_env.iter().copied())
            .arg("--exact")
            .arg("router_child_entrypoint")
            .arg("--nocapture")
            .env(CHILD_ENV, "auth-subscriptions")
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl_endpoint)
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl_endpoint)
            .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol_endpoint)
            .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("authenticated subscriptions router child should start");
        let stderr = child.stderr.take().expect("piped child stderr");
        let stderr_reader = thread::spawn(move || {
            let mut text = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut text);
            text
        });
        (Self::from_child(child, false).0, stderr_reader)
    }

    fn spawn_static_with_logs(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        extra_env: &[(&str, &str)],
    ) -> (Self, std::sync::mpsc::Receiver<Value>) {
        let (logs, receiver) = std::sync::mpsc::channel();
        let router = Self::spawn_static_child(
            "static",
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
            extra_env,
        );
        (
            Self::from_child_with_logs(router, false, Some(logs)).0,
            receiver,
        )
    }

    fn spawn_authenticated(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
    ) -> Self {
        Self::spawn_authenticated_mode(
            "auth",
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
            products_protocol_endpoint,
            reviews_protocol_endpoint,
        )
    }

    fn spawn_authenticated_subscriptions(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
    ) -> Self {
        Self::spawn_authenticated_mode(
            "auth-subscriptions",
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
            products_protocol_endpoint,
            reviews_protocol_endpoint,
        )
    }

    fn spawn_authenticated_subscriptions_polling(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
    ) -> Self {
        Self::spawn_authenticated_mode(
            "auth-subscriptions-polling",
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
            products_protocol_endpoint,
            reviews_protocol_endpoint,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_admin(
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
    ) -> (Self, SocketAddr) {
        let child = Command::new(env::current_exe().expect("test executable path"))
            .arg("--exact")
            .arg("router_child_entrypoint")
            .arg("--nocapture")
            .env(CHILD_ENV, "admin")
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl_endpoint)
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl_endpoint)
            .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol_endpoint)
            .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("administrative router child should start");
        let (router, admin) = Self::from_child(child, true);
        (router, admin.expect("bound admin address"))
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_authenticated_mode(
        mode: &str,
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
    ) -> Self {
        Self::spawn_authenticated_mode_with_env(
            mode,
            products_endpoint,
            reviews_endpoint,
            products_sdl_endpoint,
            reviews_sdl_endpoint,
            products_protocol_endpoint,
            reviews_protocol_endpoint,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_authenticated_mode_with_env_and_admin(
        mode: &str,
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
        extra_env: &[(&str, &str)],
    ) -> (Self, SocketAddr) {
        let child = Command::new(env::current_exe().expect("test executable path"))
            .envs(extra_env.iter().copied())
            .env(WS_ENABLE_ADMIN_ENV, "1")
            .arg("--exact")
            .arg("router_child_entrypoint")
            .arg("--nocapture")
            .env(CHILD_ENV, mode)
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl_endpoint)
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl_endpoint)
            .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol_endpoint)
            .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("authenticated router child should start");
        let (router, admin) = Self::from_child(child, true);
        (router, admin.expect("admin address should be reported"))
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_authenticated_mode_with_env(
        mode: &str,
        products_endpoint: String,
        reviews_endpoint: String,
        products_sdl_endpoint: String,
        reviews_sdl_endpoint: String,
        products_protocol_endpoint: String,
        reviews_protocol_endpoint: String,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let child = Command::new(env::current_exe().expect("test executable path"))
            .envs(extra_env.iter().copied())
            .arg("--exact")
            .arg("router_child_entrypoint")
            .arg("--nocapture")
            .env(CHILD_ENV, mode)
            .env(PRODUCTS_ENDPOINT_ENV, products_endpoint)
            .env(REVIEWS_ENDPOINT_ENV, reviews_endpoint)
            .env(PRODUCTS_SDL_ENDPOINT_ENV, products_sdl_endpoint)
            .env(REVIEWS_SDL_ENDPOINT_ENV, reviews_sdl_endpoint)
            .env(PRODUCTS_PROTOCOL_ENDPOINT_ENV, products_protocol_endpoint)
            .env(REVIEWS_PROTOCOL_ENDPOINT_ENV, reviews_protocol_endpoint)
            .env("RUST_TEST_THREADS", "1")
            .env("RUST_LOG", "error")
            // The graceful child shuts down when the parent closes this pipe.
            .stdin(if mode == "auth-subscriptions-graceful" {
                Stdio::piped()
            } else {
                Stdio::inherit()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("authenticated router child should start");
        Self::from_child(child, false).0
    }

    fn wait_until_ready(&mut self) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            if self.health_check() {
                return;
            }
            let status = {
                let mut child = lock_child(&self.child);
                child
                    .as_mut()
                    .and_then(|child| child.try_wait().expect("router child status"))
            };
            if let Some(status) = status {
                panic!("router child exited before readiness with {status}");
            }
            assert!(
                Instant::now() < deadline,
                "router did not become ready within {TEST_TIMEOUT:?}"
            );
            // Kept: readiness is only observable through the health probe.
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn health_check(&self) -> bool {
        self.probe("/health") == 200
    }

    fn probe(&self, path: &str) -> u16 {
        raw_http(self.address, "GET", path, &[], None)
            .map(|response| response.status)
            .unwrap_or_default()
    }

    fn graphql_at(&self, path: &str, payload: Value, headers: &[(&str, &str)]) -> Value {
        let (status, value) = self.graphql_response_at(path, payload, headers);
        assert_eq!(status, 200, "router response: {value}");
        value
    }

    fn graphql_response_at(
        &self,
        path: &str,
        payload: Value,
        headers: &[(&str, &str)],
    ) -> (u16, Value) {
        let body = serde_json::to_vec(&payload).expect("request JSON should serialize");
        let response = raw_http(self.address, "POST", path, headers, Some(&body))
            .expect("router should respond over loopback HTTP");
        let value =
            serde_json::from_slice(&response.body).expect("router response should be GraphQL JSON");
        (response.status, value)
    }

    /// Like [`Self::graphql_response_at`], but checks the status and media
    /// type before decoding the body.
    fn graphql_expecting(
        &self,
        path: &str,
        payload: Value,
        headers: &[(&str, &str)],
        expected_status: u16,
    ) -> Value {
        let body = serde_json::to_vec(&payload).expect("request JSON should serialize");
        let response = raw_http(self.address, "POST", path, headers, Some(&body))
            .expect("router should respond over loopback HTTP");
        expect_graphql_json(
            &response,
            expected_status,
            &format!("POST {path} {payload}"),
        )
    }

    fn stop(&mut self) {
        let Some(mut child) = lock_child(&self.child).take() else {
            return;
        };
        // Best-effort teardown of a fixture that may already be gone.
        let _ = child.kill();
        let status = child.wait().expect("router child should terminate");
        assert!(
            !status.success(),
            "the test router is deliberately terminated"
        );
    }
}

impl Drop for TestRouter {
    fn drop(&mut self) {
        if Arc::strong_count(&self.child) != 1 {
            return;
        }
        let Some(mut child) = lock_child(&self.child).take() else {
            return;
        };
        // Best-effort teardown of a fixture that may already be gone.
        let _ = child.kill();
        // Best-effort teardown of a fixture that may already be gone.
        let _ = child.wait();
    }
}

fn lock_child(child: &Mutex<Option<Child>>) -> std::sync::MutexGuard<'_, Option<Child>> {
    child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct TemporaryConfig {
    directory: PathBuf,
}

impl TemporaryConfig {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let directory = env::temp_dir().join(format!(
            "graphql-orm-router-wire-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).expect("temporary router directory should be created");
        Self { directory }
    }
}

impl Drop for TemporaryConfig {
    fn drop(&mut self) {
        // Best-effort teardown of a fixture that may already be gone.
        let _ = fs::remove_dir_all(&self.directory);
    }
}

#[derive(Clone, Copy)]
enum SubgraphKind {
    Products,
    Reviews,
}

#[derive(Default)]
struct QuietSubscriptions {
    burst: AtomicBool,
    burst_quiet_tail: AtomicBool,
    enabled: AtomicBool,
    active: AtomicUsize,
    started: AtomicUsize,
    saw_refreshed_bearer: AtomicBool,
    ordinals: Mutex<std::collections::BTreeSet<usize>>,
    live_events: Mutex<std::collections::VecDeque<String>>,
    live_events_ready: Condvar,
}

impl QuietSubscriptions {
    fn active_ordinals(&self) -> Vec<usize> {
        self.ordinals
            .lock()
            .expect("quiet subscription lock")
            .iter()
            .copied()
            .collect()
    }

    fn push_live_event(&self, name: impl Into<String>) {
        self.live_events
            .lock()
            .expect("live events lock")
            .push_back(name.into());
        self.live_events_ready.notify_all();
    }
}

struct QuietSubscription {
    state: Arc<QuietSubscriptions>,
    ordinal: usize,
}

impl QuietSubscription {
    fn new(state: Arc<QuietSubscriptions>) -> Self {
        state.active.fetch_add(1, Ordering::AcqRel);
        let ordinal = state.started.fetch_add(1, Ordering::AcqRel) + 1;
        state
            .ordinals
            .lock()
            .expect("quiet subscription lock")
            .insert(ordinal);
        Self { state, ordinal }
    }
}

impl Drop for QuietSubscription {
    fn drop(&mut self) {
        self.state.active.fetch_sub(1, Ordering::AcqRel);
        self.state
            .ordinals
            .lock()
            .expect("quiet subscription lock")
            .remove(&self.ordinal);
    }
}

struct LoopbackSubgraph {
    address: SocketAddr,
    opens: Arc<AtomicUsize>,
    delay_ms: Arc<AtomicUsize>,
    review_body_len: Arc<AtomicUsize>,
    saw_approved_header: Arc<AtomicBool>,
    saw_blocked_header: Arc<AtomicBool>,
    saw_bearer_header: Arc<AtomicBool>,
    saw_internal_connection_header: Arc<AtomicBool>,
    slow_gate: Arc<SlowGate>,
    quiet: Arc<QuietSubscriptions>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct SubgraphHandlerState {
    opens: Arc<AtomicUsize>,
    delay_ms: Arc<AtomicUsize>,
    review_body_len: Arc<AtomicUsize>,
    saw_approved_header: Arc<AtomicBool>,
    saw_blocked_header: Arc<AtomicBool>,
    saw_bearer_header: Arc<AtomicBool>,
    saw_internal_connection_header: Arc<AtomicBool>,
    slow_gate: Arc<SlowGate>,
    quiet: Arc<QuietSubscriptions>,
    stopping: Arc<AtomicBool>,
}

impl LoopbackSubgraph {
    fn start(kind: SubgraphKind) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback subgraph bind");
        let address = listener.local_addr().expect("subgraph address");
        let opens = Arc::new(AtomicUsize::new(0));
        let delay_ms = Arc::new(AtomicUsize::new(0));
        let review_body_len = Arc::new(AtomicUsize::new(0));
        let saw_approved_header = Arc::new(AtomicBool::new(false));
        let saw_blocked_header = Arc::new(AtomicBool::new(false));
        let saw_bearer_header = Arc::new(AtomicBool::new(false));
        let saw_internal_connection_header = Arc::new(AtomicBool::new(false));
        let slow_gate = Arc::new(SlowGate::default());
        let quiet = Arc::new(QuietSubscriptions::default());
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_state = SubgraphHandlerState {
            opens: opens.clone(),
            delay_ms: delay_ms.clone(),
            review_body_len: review_body_len.clone(),
            saw_approved_header: saw_approved_header.clone(),
            saw_blocked_header: saw_blocked_header.clone(),
            saw_bearer_header: saw_bearer_header.clone(),
            saw_internal_connection_header: saw_internal_connection_header.clone(),
            slow_gate: slow_gate.clone(),
            quiet: quiet.clone(),
            stopping: stopping.clone(),
        };
        let thread = thread::spawn(move || {
            // Blocking accept; `Drop` sets `stopping` and connects to wake it.
            while let Ok((stream, _)) = listener.accept() {
                if thread_state.stopping.load(Ordering::Acquire) {
                    return;
                }
                let state = thread_state.clone();
                thread::spawn(move || handle_subgraph(stream, kind, state));
            }
        });
        Self {
            address,
            opens,
            delay_ms,
            review_body_len,
            saw_approved_header,
            saw_blocked_header,
            saw_bearer_header,
            saw_internal_connection_header,
            slow_gate,
            quiet,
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

    fn set_review_body_len(&self, len: usize) {
        self.review_body_len.store(len, Ordering::Release);
    }

    fn saw_approved_header(&self) -> bool {
        self.saw_approved_header.load(Ordering::Acquire)
    }

    fn saw_blocked_header(&self) -> bool {
        self.saw_blocked_header.load(Ordering::Acquire)
    }

    fn saw_bearer_header(&self) -> bool {
        self.saw_bearer_header.load(Ordering::Acquire)
    }

    fn saw_internal_connection_header(&self) -> bool {
        self.saw_internal_connection_header.load(Ordering::Acquire)
    }

    fn wait_for_slow_request(&self) {
        self.slow_gate.wait_for_started();
    }

    fn release_slow_request(&self) {
        self.slow_gate.release();
    }
}

impl Drop for LoopbackSubgraph {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.slow_gate.release();
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            // Join the fixture worker during best-effort teardown.
            let _ = thread.join();
        }
    }
}

struct LoopbackSdl {
    address: SocketAddr,
    state: Arc<Mutex<LoopbackEndpointState>>,
    fetches: Arc<AtomicUsize>,
    conditional_fetches: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct LoopbackEndpointState {
    body: String,
    etag: String,
    status: u16,
    redirect: Option<String>,
}

impl LoopbackSdl {
    fn start(sdl: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback SDL bind");
        let address = listener.local_addr().expect("SDL listener address");
        let state = Arc::new(Mutex::new(LoopbackEndpointState {
            body: sdl.to_owned(),
            etag: "test-sdl-v1".to_owned(),
            status: 200,
            redirect: None,
        }));
        let fetches = Arc::new(AtomicUsize::new(0));
        let conditional_fetches = Arc::new(AtomicUsize::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_fetches = fetches.clone();
        let thread_conditional_fetches = conditional_fetches.clone();
        let thread_stopping = stopping.clone();
        let thread = thread::spawn(move || {
            // Blocking accept; `Drop` sets `stopping` and connects to wake it.
            while let Ok((mut stream, _)) = listener.accept() {
                if thread_stopping.load(Ordering::Acquire) {
                    return;
                }
                let Ok((head, _)) = read_head_and_body(&mut stream) else {
                    continue;
                };
                if !has_header(&head, "authorization", "Bearer schema-secret") {
                    // The client may close this fixture connection early.
                    let _ = write_http_response(stream, 401, b"{}");
                    continue;
                }
                thread_fetches.fetch_add(1, Ordering::AcqRel);
                let snapshot = thread_state
                    .lock()
                    .expect("loopback SDL endpoint state")
                    .clone();
                if let Some(location) = &snapshot.redirect {
                    // The client may close this fixture connection early.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {} Redirect\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        snapshot.status, location
                    );
                } else if snapshot.status != 200 {
                    // The client may close this fixture connection early.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {} Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        snapshot.status
                    );
                } else if has_header(&head, "if-none-match", &format!("\"{}\"", snapshot.etag)) {
                    thread_conditional_fetches.fetch_add(1, Ordering::AcqRel);
                    // The client may close this fixture connection early.
                    let _ =
                        stream.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
                } else {
                    // The client may close this fixture connection early.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/graphql\r\nETag: \"{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        snapshot.etag,
                        snapshot.body.len(),
                        snapshot.body
                    );
                }
            }
        });
        Self {
            address,
            state,
            fetches,
            conditional_fetches,
            stopping,
            thread: Some(thread),
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}/sdl", self.address)
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::Acquire)
    }

    fn conditional_fetches(&self) -> usize {
        self.conditional_fetches.load(Ordering::Acquire)
    }

    fn set(&self, sdl: &str, etag: &str, status: u16) {
        let mut state = self.state.lock().expect("loopback SDL endpoint state");
        state.body = sdl.to_owned();
        state.etag = etag.to_owned();
        state.status = status;
        state.redirect = None;
    }
}

impl Drop for LoopbackSdl {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            // Join the fixture worker during best-effort teardown.
            let _ = thread.join();
        }
    }
}

struct LoopbackProtocol {
    address: SocketAddr,
    state: Arc<Mutex<LoopbackEndpointState>>,
    fetches: Arc<AtomicUsize>,
    conditional_fetches: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LoopbackProtocol {
    fn start(descriptor: SubgraphDescriptor) -> Self {
        let body = serde_json::to_string(&descriptor).expect("protocol descriptor JSON");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback protocol bind");
        let address = listener.local_addr().expect("protocol listener address");
        let state = Arc::new(Mutex::new(LoopbackEndpointState {
            body,
            etag: "test-protocol-v1".to_owned(),
            status: 200,
            redirect: None,
        }));
        let fetches = Arc::new(AtomicUsize::new(0));
        let conditional_fetches = Arc::new(AtomicUsize::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_fetches = fetches.clone();
        let thread_conditional_fetches = conditional_fetches.clone();
        let thread_stopping = stopping.clone();
        let thread = thread::spawn(move || {
            // Blocking accept; `Drop` sets `stopping` and connects to wake it.
            while let Ok((mut stream, _)) = listener.accept() {
                if thread_stopping.load(Ordering::Acquire) {
                    return;
                }
                let Ok((head, _)) = read_head_and_body(&mut stream) else {
                    continue;
                };
                if !has_header(&head, "authorization", "Bearer schema-secret") {
                    // The client may close this fixture connection early.
                    let _ = write_http_response(stream, 401, b"{}");
                    continue;
                }
                thread_fetches.fetch_add(1, Ordering::AcqRel);
                let snapshot = thread_state
                    .lock()
                    .expect("loopback protocol endpoint state")
                    .clone();
                if let Some(location) = &snapshot.redirect {
                    // The client may close this fixture connection early.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {} Redirect\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        snapshot.status, location
                    );
                } else if snapshot.status != 200 {
                    // The client may close this fixture connection early.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {} Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        snapshot.status
                    );
                } else if has_header(&head, "if-none-match", &format!("\"{}\"", snapshot.etag)) {
                    thread_conditional_fetches.fetch_add(1, Ordering::AcqRel);
                    // The client may close this fixture connection early.
                    let _ =
                        stream.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
                } else {
                    // The client may close this fixture connection early.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        snapshot.etag,
                        snapshot.body.len(),
                        snapshot.body
                    );
                }
            }
        });
        Self {
            address,
            state,
            fetches,
            conditional_fetches,
            stopping,
            thread: Some(thread),
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}/.well-known/graphql-router", self.address)
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::Acquire)
    }

    fn conditional_fetches(&self) -> usize {
        self.conditional_fetches.load(Ordering::Acquire)
    }

    fn set(&self, descriptor: SubgraphDescriptor, etag: &str, status: u16) {
        let mut state = self.state.lock().expect("loopback protocol endpoint state");
        state.body = serde_json::to_string(&descriptor).expect("protocol descriptor JSON");
        state.etag = etag.to_owned();
        state.status = status;
        state.redirect = None;
    }

    fn set_raw(&self, body: String, etag: &str, status: u16) {
        let mut state = self.state.lock().expect("loopback protocol endpoint state");
        state.body = body;
        state.etag = etag.to_owned();
        state.status = status;
        state.redirect = None;
    }

    fn redirect_to(&self, location: String) {
        let mut state = self.state.lock().expect("loopback protocol endpoint state");
        state.body.clear();
        state.etag = "redirect".to_owned();
        state.status = 302;
        state.redirect = Some(location);
    }
}

impl Drop for LoopbackProtocol {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            // Join the fixture worker during best-effort teardown.
            let _ = thread.join();
        }
    }
}

fn protocol_endpoint(value: String) -> AdvertisedEndpoint {
    AdvertisedEndpoint::try_from(value).expect("test protocol endpoint")
}

fn protocol_descriptor(
    name: &str,
    graphql_url: String,
    schema_url: String,
    operations: Vec<OperationDescriptor>,
) -> SubgraphDescriptor {
    let has_subscriptions = operations
        .iter()
        .any(|operation| operation.root_type == RootOperationType::Subscription);
    let mut descriptor = SubgraphDescriptor {
        protocol_version: ProtocolVersion { major: 1, minor: 0 },
        subgraph: SubgraphIdentity {
            id: SubgraphId::try_from(format!("{name}-service")).unwrap(),
            name: SubgraphName::try_from(name.to_owned()).unwrap(),
        },
        graphql: GraphqlEndpoints {
            http: protocol_endpoint(graphql_url),
            websocket: None,
        },
        schema: SchemaAdvertisement {
            url: protocol_endpoint(schema_url),
        },
        capabilities: CapabilitySet {
            subscriptions: has_subscriptions,
            authorization_metadata: true,
            schema_fingerprints: true,
        },
        required_semantics: vec![
            "authorizationMetadata".to_owned(),
            "scopeTemplates".to_owned(),
        ],
        operations,
        extensions: Vec::new(),
        fingerprints: DescriptorFingerprints {
            schema: Fingerprint::sha256(format!("{name} schema")),
            authorization: Fingerprint::sha256("placeholder"),
            combined: Fingerprint::sha256("placeholder"),
        },
    };
    descriptor.fingerprints.authorization = descriptor.authorization_fingerprint();
    descriptor.fingerprints.combined = descriptor.combined_fingerprint();
    descriptor
}

fn authenticated_product_operations(include_v2: bool) -> Vec<OperationDescriptor> {
    let mut operations = vec![
        OperationDescriptor {
            root_type: RootOperationType::Query,
            field_name: "product".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization: AuthorizationRequirement::Authenticated,
        },
        OperationDescriptor {
            root_type: RootOperationType::Mutation,
            field_name: "renameProduct".to_owned(),
            arguments: vec![
                ArgumentDescriptor {
                    name: "id".to_owned(),
                    graphql_type: "ID!".to_owned(),
                    required: true,
                },
                ArgumentDescriptor {
                    name: "name".to_owned(),
                    graphql_type: "String!".to_owned(),
                    required: true,
                },
            ],
            authorization: AuthorizationRequirement::Authenticated,
        },
        OperationDescriptor {
            root_type: RootOperationType::Subscription,
            field_name: "productChanged".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization: AuthorizationRequirement::AllScopes {
                scopes: vec![scope("products.{id}.events")],
            },
        },
    ];
    if include_v2 {
        operations.push(OperationDescriptor {
            root_type: RootOperationType::Query,
            field_name: "version".to_owned(),
            arguments: Vec::new(),
            authorization: AuthorizationRequirement::Authenticated,
        });
        operations.push(OperationDescriptor {
            root_type: RootOperationType::Subscription,
            field_name: "productChangedV2".to_owned(),
            arguments: vec![ArgumentDescriptor {
                name: "id".to_owned(),
                graphql_type: "ID!".to_owned(),
                required: true,
            }],
            authorization: AuthorizationRequirement::AllScopes {
                scopes: vec![scope("products.{id}.events")],
            },
        });
    }
    operations
}

fn scope(value: &str) -> ScopeTemplate {
    ScopeTemplate::parse(value).unwrap()
}

#[derive(Default)]
struct SlowGate {
    state: Mutex<SlowGateState>,
    changed: Condvar,
}

#[derive(Default)]
struct SlowGateState {
    started: usize,
    released: bool,
}

impl SlowGate {
    fn hold_until_released(&self) {
        let mut state = self.state.lock().expect("slow gate lock");
        state.started += 1;
        self.changed.notify_all();
        while !state.released {
            state = self.changed.wait(state).expect("slow gate wait");
        }
    }

    fn wait_for_started(&self) {
        self.wait_for_started_count(1);
    }

    fn wait_for_started_count(&self, count: usize) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        let mut state = self.state.lock().expect("slow gate lock");
        while state.started < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "slow request did not reach products");
            let (next, timeout) = self
                .changed
                .wait_timeout(state, remaining)
                .expect("slow gate wait");
            state = next;
            assert!(
                !timeout.timed_out() || state.started >= count,
                "slow request timed out"
            );
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().expect("slow gate lock");
        state.released = true;
        self.changed.notify_all();
    }
}

fn handle_subgraph(stream: TcpStream, kind: SubgraphKind, state: SubgraphHandlerState) {
    state.opens.fetch_add(1, Ordering::AcqRel);
    let Ok(request) = read_http_request(stream) else {
        return;
    };
    if request.head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, _)| {
            name.trim()
                .eq_ignore_ascii_case(INTERNAL_SUBSCRIPTION_CONNECTION_HEADER)
        })
    }) {
        state
            .saw_internal_connection_header
            .store(true, Ordering::Release);
    }
    if matches!(kind, SubgraphKind::Products) && has_header(&request.head, "upgrade", "websocket") {
        // The client may close this fixture connection early.
        let _ = handle_subgraph_websocket(request, &state);
        return;
    }
    if has_header(&request.head, "x-approved", "yes") {
        state.saw_approved_header.store(true, Ordering::Release);
    }
    if has_header(&request.head, "x-blocked", "no") {
        state.saw_blocked_header.store(true, Ordering::Release);
    }
    if has_header(&request.head, "authorization", "Bearer product-p1") {
        state.saw_bearer_header.store(true, Ordering::Release);
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&request.body) else {
        return;
    };
    let query = payload["query"].as_str().unwrap_or_default();

    let delay = state.delay_ms.load(Ordering::Acquire);
    if delay != 0 {
        // Two serial waits inside a single upstream fetch.
        thread::sleep(Duration::from_millis(delay as u64 / 2));
        thread::sleep(Duration::from_millis(delay as u64 / 2));
    }

    if matches!(kind, SubgraphKind::Products) && query.contains("slow") {
        state.slow_gate.hold_until_released();
    }

    if matches!(kind, SubgraphKind::Products) && query.contains("subscription") {
        let (field, name) = if query.contains("productChangedV2") {
            ("productChangedV2", "v2")
        } else {
            ("productChanged", "v1")
        };
        if state.quiet.burst.load(Ordering::Acquire) {
            let mut stream = request.stream;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
            for sequence in 0..1000 {
                let event = json!({"data": {field: {"id": "p1", "name": sequence.to_string()}}});
                if writeln!(stream, "event: next\ndata: {event}\n").is_err() {
                    break;
                }
            }
            if state.quiet.burst_quiet_tail.load(Ordering::Acquire) {
                // The client may close this fixture connection early.
                let _ = stream.flush();
                while !state.stopping.load(Ordering::Acquire) {
                    // Kept: heartbeat interval; a failed write ends the stream.
                    thread::sleep(Duration::from_millis(25));
                    if stream
                        .write_all(b": heartbeat\n\n")
                        .and_then(|_| stream.flush())
                        .is_err()
                    {
                        break;
                    }
                }
                return;
            }
            // The client may close this fixture connection early.
            let _ = stream.write_all(b"event: complete\ndata: {}\n\n");
            // The client may close this fixture connection early.
            let _ = stream.flush();
            return;
        }
        let event = json!({"data": {field: {"id": "p1", "name": name}}});
        // The client may close this fixture connection early.
        let _ = write_sse_subscription(request.stream, &event, &state.stopping);
        return;
    }

    let response = match kind {
        SubgraphKind::Products if query.contains("items") => {
            let extensions = if query.contains("internal") {
                json!({"code": "INTERNAL_ERROR", "private": "private-extension"})
            } else if query.contains("forbidden") {
                json!({"code": "FORBIDDEN", "private": "private-extension"})
            } else if query.contains("lowercase") {
                json!({"code": "invalid_input"})
            } else if query.contains("no-code") {
                json!({})
            } else {
                json!({"code": "INVALID_INPUT"})
            };
            let error = json!({
                "message": original_items_error(),
                "path": ["b"],
                "extensions": extensions
            });
            json!({
                "data": {"a": {"total": 123456789}, "b": null},
                "errors": vec![error; if query.contains("burst") { 3 } else { 1 }]
            })
        }
        SubgraphKind::Products if query.contains("_entities") => {
            json!({"data": {"_entities": [{"id": "p1", "name": "desk"}]}})
        }
        // A refused write carrying the generated services' `outcome`
        // extension, named by the `outcome-<value>` argument.
        SubgraphKind::Products if query.contains("renameProduct") && query.contains("outcome-") => {
            let mut extensions = json!({"code": "CONFLICT"});
            for outcome in ["refused", "failed", "committed", "unknown"] {
                if query.contains(&format!("outcome-{outcome}")) {
                    extensions["outcome"] = json!(outcome);
                }
            }
            json!({
                "data": {"renameProduct": null},
                "errors": [{
                    "message": "test-owned downstream write error",
                    "path": ["renameProduct"],
                    "extensions": extensions
                }]
            })
        }
        SubgraphKind::Products if query.contains("downstream-refusal") => json!({
            "data": {"product": null},
            "errors": [{
                "message": "test-owned downstream refusal",
                "path": ["product"],
                "extensions": {"code": "FORBIDDEN"}
            }]
        }),
        SubgraphKind::Products if query.contains("renameProduct") => {
            json!({"data": {"renameProduct": {"id": "p1", "name": "renamed"}}})
        }
        SubgraphKind::Products if query.contains("version") => json!({"data": {"version": "v2"}}),
        SubgraphKind::Products if query.contains("failure") => json!({
            "data": {"product": null},
            "errors": [{
                "message": "test-owned downstream failure",
                "path": ["product"],
                "extensions": {"code": "SUBGRAPH_FAILURE"}
            }]
        }),
        SubgraphKind::Products => {
            if let Some(rest) = query.split("sized-").nth(1) {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(len) = digits.parse::<usize>() {
                    let id = format!("sized-{len}");
                    let payload_name = "x".repeat(len);
                    let response = json!({"data": {"product": {"id": id, "name": payload_name}}});
                    let _ = write_http_response(
                        request.stream,
                        200,
                        &serde_json::to_vec(&response).expect("sized response JSON"),
                    );
                    return;
                }
            }
            let id = if query.contains("slow") {
                "slow"
            } else if query.contains("partial") {
                "partial"
            } else {
                "p1"
            };
            json!({"data": {"product": {"id": id, "name": "desk"}}})
        }
        // Products answered first; this later fetch fails.
        SubgraphKind::Reviews if payload["variables"].to_string().contains("partial") => json!({
            "data": {"_entities": [null]},
            "errors": [{
                "message": "test-owned review failure",
                "path": ["_entities", 0, "reviews"],
                "extensions": {"code": "BAD_USER_INPUT"}
            }]
        }),
        SubgraphKind::Reviews => {
            let body_len = state.review_body_len.load(Ordering::Acquire);
            if body_len > 0 {
                let body = "r".repeat(body_len);
                let response = json!({"data": {"_entities": [{"reviews": [{"body": body}]}]}});
                let _ = write_http_response(
                    request.stream,
                    200,
                    &serde_json::to_vec(&response).expect("sized review JSON"),
                );
                return;
            }
            json!({"data": {"_entities": [{"reviews": [{"body": "excellent"}]}]}})
        }
    };
    // The client may close this fixture connection early.
    let _ = write_http_response(
        request.stream,
        200,
        &serde_json::to_vec(&response).expect("response JSON"),
    );
}

fn handle_subgraph_websocket(
    mut request: HttpRequest,
    state: &SubgraphHandlerState,
) -> io::Result<()> {
    let key = header_value(&request.head, "sec-websocket-key")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing WebSocket key"))?;
    let mut digest = Sha1::new();
    digest.update(key.as_bytes());
    digest.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = BASE64.encode(digest.finalize());
    write!(
        request.stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n\r\n"
    )?;
    request.stream.flush()?;

    let init = read_client_websocket_json(&mut request.stream)?;
    if init["type"] != "connection_init" {
        return write_server_websocket_close(&mut request.stream, 4400, "init required");
    }
    let authorization = init["payload"].as_object().and_then(|payload| {
        payload.iter().find_map(|(name, value)| {
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.as_str())
                .flatten()
        })
    });
    if !matches!(
        authorization,
        Some(
            "Bearer product-events"
                | "Bearer product-events-refreshed"
                | "Bearer short-lived"
                | "Bearer role-events"
                | "Bearer panicking-scope"
        )
    ) {
        return write_server_websocket_close(&mut request.stream, 4401, "unauthorized");
    }
    state.saw_bearer_header.store(true, Ordering::Release);
    if authorization == Some("Bearer product-events-refreshed") {
        state
            .quiet
            .saw_refreshed_bearer
            .store(true, Ordering::Release);
    }
    // Longer than the test deadline: an idle fixture timeout cannot make the
    // cancellation assertion pass. Dropping a connection releases its guards.
    if state.quiet.enabled.load(Ordering::Acquire) {
        request.stream.set_read_timeout(Some(TEST_TIMEOUT * 3))?;
    }
    let mut quiet_operations = std::collections::BTreeMap::new();
    write_server_websocket_json(&mut request.stream, &json!({"type": "connection_ack"}))?;

    loop {
        let message = match read_client_websocket_json(&mut request.stream) {
            Ok(message) => message,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        match message["type"].as_str() {
            Some("subscribe") => {
                let id = message["id"].as_str().unwrap_or_default();
                let query = message["payload"]["query"].as_str().unwrap_or_default();
                if state.quiet.enabled.load(Ordering::Acquire) {
                    quiet_operations
                        .insert(id.to_owned(), QuietSubscription::new(state.quiet.clone()));
                    if query.contains("__typename") {
                        let event = json!({
                            "type": "next",
                            "id": id,
                            "payload": {"data": {"productChanged": {"__typename": "Product", "id": "p1", "name": "event"}}}
                        });
                        write_server_websocket_json(&mut request.stream, &event)?;
                        continue;
                    }
                    if query.contains("productChanged") {
                        let mut writer = request.stream.try_clone()?;
                        let quiet = state.quiet.clone();
                        let stopping = state.stopping.clone();
                        let sub_id = id.to_owned();
                        thread::spawn(move || {
                            while !stopping.load(Ordering::Acquire) {
                                let event_name = {
                                    let mut queue =
                                        quiet.live_events.lock().expect("live events lock");
                                    loop {
                                        if let Some(name) = queue.pop_front() {
                                            break Some(name);
                                        }
                                        if stopping.load(Ordering::Acquire)
                                            || quiet.active.load(Ordering::Acquire) == 0
                                        {
                                            break None;
                                        }
                                        let (next, _) = quiet
                                            .live_events_ready
                                            .wait_timeout(queue, Duration::from_millis(50))
                                            .expect("live events condvar");
                                        queue = next;
                                    }
                                };
                                let Some(event_name) = event_name else {
                                    return;
                                };
                                let event = json!({
                                    "type": "next",
                                    "id": sub_id,
                                    "payload": {"data": {"productChanged": {"id": "p1", "name": event_name}}}
                                });
                                if write_server_websocket_json(&mut writer, &event).is_err() {
                                    return;
                                }
                            }
                        });
                    }
                    continue;
                }
                if query.contains("failure") {
                    write_server_websocket_close(&mut request.stream, 1011, "upstream failure")?;
                    return Ok(());
                }
                if query.contains("id: \"missing\"") {
                    continue;
                }
                let field = if query.contains("productChangedV2") {
                    "productChangedV2"
                } else {
                    "productChanged"
                };
                if state.quiet.burst.load(Ordering::Acquire) {
                    let mut coalesced = Vec::new();
                    for sequence in 0..1000 {
                        write_server_websocket_json(
                            &mut coalesced,
                            &json!({
                                "type": "next", "id": id,
                                "payload": {"data": {field: {"id": "p1", "name": sequence.to_string()}}}
                            }),
                        )?;
                    }
                    request.stream.write_all(&coalesced)?;
                    if !state.quiet.burst_quiet_tail.load(Ordering::Acquire) {
                        write_server_websocket_json(
                            &mut request.stream,
                            &json!({"type": "complete", "id": id}),
                        )?;
                    }
                    continue;
                }
                let event = json!({
                    "type": "next",
                    "id": id,
                    "payload": {"data": {field: {"id": "p1", "name": "websocket"}}}
                });
                write_server_websocket_json(&mut request.stream, &event)?;
            }
            Some("complete") => {
                if let Some(id) = message["id"].as_str() {
                    quiet_operations.remove(id);
                }
            }
            Some("ping") => {
                write_server_websocket_json(&mut request.stream, &json!({"type": "pong"}))?;
            }
            Some("pong") => {}
            _ => return Ok(()),
        }
    }
}

fn header_value<'a>(head: &'a str, expected_name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        line.split_once(':').and_then(|(name, value)| {
            name.eq_ignore_ascii_case(expected_name)
                .then(|| value.trim())
        })
    })
}

fn read_client_websocket_json(stream: &mut TcpStream) -> io::Result<Value> {
    loop {
        let (opcode, payload) = read_masked_websocket_frame(stream)?;
        match opcode {
            0x1 => {
                return serde_json::from_slice(&payload)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            }
            0x8 => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            0x9 => write_unmasked_websocket_frame(stream, 0xA, &payload)?,
            0xA => {}
            _ => return Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }
}

fn read_masked_websocket_frame(stream: &mut TcpStream) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0_u8; 2];
    stream.read_exact(&mut header)?;
    if header[0] & 0x80 == 0 || header[1] & 0x80 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid client WebSocket frame",
        ));
    }
    let opcode = header[0] & 0x0F;
    let length = websocket_payload_length(stream, header[1] & 0x7F)?;
    let mut mask = [0_u8; 4];
    stream.read_exact(&mut mask)?;
    let mut payload = vec![0_u8; length];
    stream.read_exact(&mut payload)?;
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % mask.len()];
    }
    Ok((opcode, payload))
}

fn websocket_payload_length(stream: &mut TcpStream, discriminator: u8) -> io::Result<usize> {
    match discriminator {
        length @ 0..=125 => Ok(usize::from(length)),
        126 => {
            let mut bytes = [0_u8; 2];
            stream.read_exact(&mut bytes)?;
            Ok(usize::from(u16::from_be_bytes(bytes)))
        }
        127 => {
            let mut bytes = [0_u8; 8];
            stream.read_exact(&mut bytes)?;
            usize::try_from(u64::from_be_bytes(bytes)).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "WebSocket frame exceeds usize")
            })
        }
        _ => unreachable!("the WebSocket length discriminator is seven bits"),
    }
}

fn write_server_websocket_json(stream: &mut impl Write, value: &Value) -> io::Result<()> {
    write_unmasked_websocket_frame(stream, 0x1, &serde_json::to_vec(value).unwrap())
}

fn write_server_websocket_close(
    stream: &mut impl Write,
    code: u16,
    reason: &str,
) -> io::Result<()> {
    let mut payload = code.to_be_bytes().to_vec();
    payload.extend_from_slice(reason.as_bytes());
    write_unmasked_websocket_frame(stream, 0x8, &payload)
}

fn write_unmasked_websocket_frame(
    stream: &mut impl Write,
    opcode: u8,
    payload: &[u8],
) -> io::Result<()> {
    stream.write_all(&[0x80 | opcode])?;
    match payload.len() {
        0..=125 => stream.write_all(&[payload.len() as u8])?,
        126..=65_535 => {
            stream.write_all(&[126])?;
            stream.write_all(&(payload.len() as u16).to_be_bytes())?;
        }
        _ => {
            stream.write_all(&[127])?;
            stream.write_all(&(payload.len() as u64).to_be_bytes())?;
        }
    }
    stream.write_all(payload)?;
    stream.flush()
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
        serde_json::to_string(event).expect("test subscription event should serialize")
    )?;
    stream.flush()?;

    // Keep the upstream stream open until Hive cancels it because its graph was
    // retired, or until fixture shutdown. Heartbeats make that cancellation
    // observable without relying on an unbounded parked worker thread.
    while !stopping.load(Ordering::Acquire) {
        // Kept: heartbeat interval; a failed write ends the stream.
        thread::sleep(Duration::from_millis(25));
        if stream.write_all(b": heartbeat\n\n").is_err() {
            break;
        }
        // The client may close this fixture connection early.
        let _ = stream.flush();
    }
    Ok(())
}

struct HttpRequest {
    stream: TcpStream,
    head: String,
    body: Vec<u8>,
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
    body: Option<&[u8]>,
) -> io::Result<HttpResponse> {
    raw_http_within(address, method, path, headers, body, TEST_TIMEOUT)
}

/// Like [`raw_http`], but a response still streaming after `read_timeout`
/// is reported as an error instead of being awaited.
fn raw_http_within(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    read_timeout: Duration,
) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(read_timeout))?;
    stream.set_write_timeout(Some(TEST_TIMEOUT))?;
    let body = body.unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    if !body.is_empty() {
        stream.write_all(b"Content-Type: application/json\r\n")?;
    }
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    stream.write_all(body)?;
    read_http_response(stream)
}

fn read_http_request(mut stream: TcpStream) -> io::Result<HttpRequest> {
    stream.set_read_timeout(Some(TEST_TIMEOUT))?;
    let (head, mut body) = read_head_and_body(&mut stream)?;
    read_http_body(&mut stream, &head, &mut body)?;
    Ok(HttpRequest { stream, head, body })
}

/// Decodes a GraphQL JSON response after checking its status and media type,
/// so an empty or non-JSON body reports what the router actually sent.
fn expect_graphql_json(response: &HttpResponse, expected_status: u16, context: &str) -> Value {
    let body = String::from_utf8_lossy(&response.body);
    assert_eq!(
        response.status, expected_status,
        "{context}: unexpected HTTP status; head: {:?}; body: {body:?}",
        response.head
    );
    let media_type = response.head.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-type").then(|| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        })
    });
    assert!(
        matches!(
            media_type.as_deref(),
            Some("application/json" | "application/graphql-response+json")
        ),
        "{context}: expected a GraphQL JSON media type, got {media_type:?}; body: {body:?}"
    );
    serde_json::from_slice(&response.body)
        .unwrap_or_else(|error| panic!("{context}: response is not JSON ({error}); body: {body:?}"))
}

fn has_header(head: &str, expected_name: &str, expected_value: &str) -> bool {
    head.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case(expected_name) && value.trim() == expected_value
        })
    })
}

fn read_http_response(mut stream: TcpStream) -> io::Result<HttpResponse> {
    let (head, mut body) = read_head_and_body(&mut stream)?;
    let status = head
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        // Malformed fixture values are treated as absent.
        .and_then(|status| status.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP status"))?;
    read_http_body(&mut stream, &head, &mut body)?;
    Ok(HttpResponse { status, head, body })
}

fn read_http_body(stream: &mut TcpStream, head: &str, body: &mut Vec<u8>) -> io::Result<()> {
    if head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value
                    .split(',')
                    .any(|value| value.trim().eq_ignore_ascii_case("chunked"))
        })
    }) {
        *body = decode_chunked_body(stream, std::mem::take(body))?;
    } else {
        read_remaining(stream, body, content_length(head)?)?;
    }
    Ok(())
}

fn read_head_and_body(stream: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTP head ended early",
            ));
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let body_start = position + 4;
            let head = String::from_utf8(bytes[..position].to_vec())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            return Ok((head, bytes[body_start..].to_vec()));
        }
        if bytes.len() > 64 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP head too large",
            ));
        }
    }
}

fn content_length(head: &str) -> io::Result<usize> {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim().parse::<usize>())
        .transpose()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        .map(|length| length.unwrap_or(0))
}

fn read_remaining(stream: &mut TcpStream, body: &mut Vec<u8>, length: usize) -> io::Result<()> {
    while body.len() < length {
        let mut buffer = vec![0_u8; length - body.len()];
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTP body ended early",
            ));
        }
        body.extend_from_slice(&buffer[..read]);
    }
    body.truncate(length);
    Ok(())
}

fn decode_chunked_body(stream: &mut TcpStream, mut buffered: Vec<u8>) -> io::Result<Vec<u8>> {
    let mut decoded = Vec::new();
    loop {
        let line_end = loop {
            if let Some(position) = buffered.windows(2).position(|window| window == b"\r\n") {
                break position;
            }
            read_more(stream, &mut buffered)?;
        };
        let length = std::str::from_utf8(&buffered[..line_end])
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
            .split(';')
            .next()
            .expect("chunk length always has a first segment");
        let length = usize::from_str_radix(length.trim(), 16)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let data_start = line_end + 2;
        let required = data_start + length + 2;
        while buffered.len() < required {
            read_more(stream, &mut buffered)?;
        }
        if &buffered[data_start + length..required] != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid chunk terminator",
            ));
        }
        if length == 0 {
            return Ok(decoded);
        }
        decoded.extend_from_slice(&buffered[data_start..data_start + length]);
        buffered.drain(..required);
    }
}

fn read_more(stream: &mut TcpStream, buffered: &mut Vec<u8>) -> io::Result<()> {
    let mut chunk = [0_u8; 1024];
    let read = stream.read(&mut chunk)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "chunked HTTP body ended early",
        ));
    }
    buffered.extend_from_slice(&chunk[..read]);
    Ok(())
}

fn write_http_response(mut stream: TcpStream, status: u16, body: &[u8]) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

fn endpoint_origin(endpoint: &str) -> String {
    let mut url = Url::parse(endpoint).expect("test endpoint URL");
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn wait_until(description: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + TEST_TIMEOUT;
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        // Kept: polling interval for a bounded wait on an observable condition.
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_graphql(mut request: impl FnMut() -> Value) -> Value {
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        let response = request();
        if response
            .get("data")
            .and_then(|data| data.get("version"))
            .is_some_and(Value::is_string)
        {
            return response;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the replacement GraphQL schema: {response}"
        );
        // Kept: polling interval; the schema swap is only visible to requests.
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn introspection_untyped_inline_fragment_is_refused_without_panic_over_http_and_websocket() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));

    let refused_queries = [
        "query { __schema { ... { queryType { name } } } }",
        "query { __type(name: \"Query\") { ... { name } } }",
        "query { s: __schema { ... { queryType { name } } } }",
        "query { __schema { types { ... { name } } } }",
        "query { __schema { ...S } } fragment S on __Schema { ... { queryType { name } } }",
    ];
    let allowed_queries = [
        "query { __type(name: \"Query\") { ... on __Type { name } } }",
        "query { __schema { ...S } } fragment S on __Schema { queryType { name } }",
        "query { ... { __schema { queryType { name } } } }",
    ];

    // 1. Anonymous HTTP with introspection enabled.
    let (mut anon_router, anon_stderr) = TestRouter::spawn_static_capturing_stderr(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        &[("PERSISTED_INTROSPECTION", "1")],
    );
    anon_router.wait_until_ready();
    for query in refused_queries {
        let (status, body) =
            anon_router.graphql_response_at("/api/graphql", json!({"query": query}), &[]);
        assert_eq!(
            status, 400,
            "anonymous HTTP must return 400 for {query}: {body}"
        );
        assert_eq!(
            body["errors"][0]["extensions"]["code"], "GRAPHQL_VALIDATION_FAILED",
            "anonymous HTTP error code for {query}: {body}"
        );
    }
    for query in allowed_queries {
        let (status, body) =
            anon_router.graphql_response_at("/api/graphql", json!({"query": query}), &[]);
        assert_eq!(
            status, 200,
            "valid introspection over anonymous HTTP for {query}: {body}"
        );
        assert!(
            body.get("errors").is_none(),
            "unexpected errors for {query}: {body}"
        );
        assert!(
            body.get("data").is_some(),
            "expected data for {query}: {body}"
        );
    }
    anon_router.stop();
    let anon_log = anon_stderr.join().expect("anon stderr reader");
    assert!(
        !anon_log.contains("panicked"),
        "anonymous router panicked during introspection: {anon_log}"
    );

    // 2. Authenticated HTTP (with bearer token) and WebSocket gateway with introspection enabled.
    let (mut auth_router, auth_stderr) =
        TestRouter::spawn_authenticated_subscriptions_capturing_stderr(
            products.endpoint(),
            reviews.endpoint(),
            products_sdl.endpoint(),
            reviews_sdl.endpoint(),
            products_protocol.endpoint(),
            reviews_protocol.endpoint(),
            &[("PERSISTED_INTROSPECTION", "1")],
        );
    auth_router.wait_until_ready();
    let bearer = [("Authorization", "Bearer product-events")];
    for query in refused_queries {
        let (status, body) =
            auth_router.graphql_response_at("/api/graphql", json!({"query": query}), &bearer);
        assert_eq!(
            status, 400,
            "authenticated HTTP must return 400 for {query}: {body}"
        );
        assert_eq!(
            body["errors"][0]["extensions"]["code"], "GRAPHQL_VALIDATION_FAILED",
            "authenticated HTTP error code for {query}: {body}"
        );
    }
    for query in allowed_queries {
        let (status, body) =
            auth_router.graphql_response_at("/api/graphql", json!({"query": query}), &bearer);
        assert_eq!(
            status, 200,
            "valid introspection over authenticated HTTP for {query}: {body}"
        );
        assert!(
            body.get("errors").is_none(),
            "unexpected errors for {query}: {body}"
        );
        assert!(
            body.get("data").is_some(),
            "expected data for {query}: {body}"
        );
    }

    let mut socket = TestWebSocket::connect_at(auth_router.address, "/api/graphql");
    socket.connection_init();
    for (index, query) in refused_queries.iter().enumerate() {
        let id = format!("bad-{index}");
        socket.subscribe(&id, query);
        let reply = socket.next_message();
        assert_eq!(reply["id"], id, "WS reply id for {query}: {reply}");
        assert_eq!(reply["type"], "error", "WS must refuse {query}: {reply}");
        assert_eq!(
            reply["payload"][0]["extensions"]["code"], "GRAPHQL_VALIDATION_FAILED",
            "WS error code for {query}: {reply}"
        );
    }
    // Connection remains open and serves valid introspection.
    socket.subscribe("good", allowed_queries[0]);
    let next = socket.next_message();
    assert_eq!(next["id"], "good", "{next}");
    assert_eq!(next["type"], "next", "{next}");
    assert!(next["payload"].get("errors").is_none(), "{next}");
    assert_eq!(next["payload"]["data"]["__type"]["name"], "Query", "{next}");
    let complete = socket.next_message();
    assert_eq!(complete["id"], "good", "{complete}");
    assert_eq!(complete["type"], "complete", "{complete}");
    socket.close();

    auth_router.stop();
    let auth_log = auth_stderr.join().expect("auth stderr reader");
    assert!(
        !auth_log.contains("panicked"),
        "authenticated router panicked during introspection: {auth_log}"
    );
}

#[test]
fn websocket_gateway_delivers_large_results_up_to_response_bound_without_disrupting_subscriptions()
{
    // Build a realistic 250-user-type schema (200 object types, 25 input types, 25 enums)
    // on top of PRODUCTS_V1 so full standard GraphQL introspection exceeds 64 KiB and verifies
    // #1597 at the default 1 MiB `subscriptions.maxResultBytes` setting.
    let mut large_schema = String::from(PRODUCTS_V1);
    for idx in 0..200 {
        use std::fmt::Write as _;
        let _ = writeln!(
            large_schema,
            "type CatalogRecord{idx:03} {{ id: ID! title: String! code: String! count: Int! active: Boolean! notes: String }}"
        );
    }
    for idx in 0..25 {
        use std::fmt::Write as _;
        let _ = writeln!(
            large_schema,
            "input CatalogFilter{idx:02} {{ id: ID titleContains: String active: Boolean limit: Int }}"
        );
        let _ = writeln!(
            large_schema,
            "enum CatalogStatus{idx:02} {{ DRAFT ACTIVE ARCHIVED }}"
        );
    }

    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(&large_schema);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));

    // Use the default `subscriptions.maxResultBytes` (1 MiB) while lowering
    // `maxClientMessageBytes` to 16 KiB to verify that the gateway result bound
    // is independent of client message limits while client messages > 16 KiB
    // still close with 4400.
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[
            (WS_MAX_CLIENT_MESSAGE_BYTES_ENV, "16384"),
            ("PERSISTED_INTROSPECTION", "1"),
        ],
    );
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.subscribe(
        "live",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    wait_until("live subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });

    // Baseline event on the sibling subscription.
    products.quiet.push_live_event("before-large");
    let baseline = socket.next_message();
    assert_eq!(baseline["id"], "live", "{baseline}");
    assert_eq!(baseline["type"], "next", "{baseline}");
    assert_eq!(
        baseline["payload"]["data"]["productChanged"]["name"],
        "before-large"
    );

    // 1. Full standard GraphQL introspection of a 250-user-type schema exceeds 64 KiB and
    //    succeeds at the default 1 MiB bound without disrupting the sibling subscription.
    const FULL_INTROSPECTION_QUERY: &str = r#"
        query IntrospectionQuery {
            __schema {
                queryType { name }
                mutationType { name }
                subscriptionType { name }
                types { ...FullType }
                directives {
                    name
                    description
                    locations
                    args { ...InputValue }
                }
            }
        }
        fragment FullType on __Type {
            kind
            name
            description
            fields(includeDeprecated: true) {
                name
                description
                args { ...InputValue }
                type { ...TypeRef }
                isDeprecated
                deprecationReason
            }
            inputFields { ...InputValue }
            interfaces { ...TypeRef }
            enumValues(includeDeprecated: true) {
                name
                description
                isDeprecated
                deprecationReason
            }
            possibleTypes { ...TypeRef }
        }
        fragment InputValue on __InputValue {
            name
            description
            type { ...TypeRef }
            defaultValue
        }
        fragment TypeRef on __Type {
            kind
            name
            ofType {
                kind
                name
                ofType {
                    kind
                    name
                    ofType {
                        kind
                        name
                    }
                }
            }
        }
    "#;
    socket.subscribe("full-introspection", FULL_INTROSPECTION_QUERY);
    let intro_next = socket.next_message();
    assert_eq!(intro_next["id"], "full-introspection");
    assert_eq!(intro_next["type"], "next");
    assert!(intro_next["payload"].get("errors").is_none());
    let intro_payload_bytes = serde_json::to_vec(&intro_next["payload"]).unwrap().len();
    let intro_type_count = intro_next["payload"]["data"]["__schema"]["types"]
        .as_array()
        .map_or(0, Vec::len);
    assert!(
        intro_type_count >= 250,
        "expected at least 250 types in full introspection response, got {intro_type_count}"
    );
    assert!(
        intro_payload_bytes > 64 * 1024 && intro_payload_bytes <= 1024 * 1024,
        "250-user-type full introspection should sit between 64 KiB and 1 MiB, got {intro_payload_bytes} bytes ({intro_type_count} types)"
    );
    let intro_complete = socket.next_message();
    assert_eq!(intro_complete["id"], "full-introspection");
    assert_eq!(intro_complete["type"], "complete");

    products.quiet.push_live_event("after-introspection");
    let event = socket.next_message();
    assert_eq!(event["id"], "live", "{event}");
    assert_eq!(event["type"], "next", "{event}");
    assert_eq!(
        event["payload"]["data"]["productChanged"]["name"],
        "after-introspection"
    );

    // 2. A result near the default 1 MiB bound is delivered, and the sibling subscription keeps receiving events.
    let near_bound_len = 1024 * 1024 - 8 * 1024;
    socket.subscribe(
        "near-default-bound",
        &format!("query {{ product(id: \"sized-{near_bound_len}\") {{ id name }} }}"),
    );
    let next = socket.next_message();
    assert_eq!(next["id"], "near-default-bound");
    assert_eq!(next["type"], "next");
    assert!(next["payload"].get("errors").is_none());
    assert_eq!(
        next["payload"]["data"]["product"]["name"]
            .as_str()
            .map(str::len),
        Some(near_bound_len)
    );
    let complete = socket.next_message();
    assert_eq!(complete["id"], "near-default-bound", "{complete}");
    assert_eq!(complete["type"], "complete", "{complete}");

    products.quiet.push_live_event("after-near-default-bound");
    let event = socket.next_message();
    assert_eq!(event["id"], "live", "{event}");
    assert_eq!(event["type"], "next", "{event}");
    assert_eq!(
        event["payload"]["data"]["productChanged"]["name"],
        "after-near-default-bound"
    );

    // 3. A result over the default 1 MiB bound is refused with RESPONSE_TOO_LARGE, and the sibling subscription keeps receiving events.
    let over_bound_len = 1024 * 1024 + 8 * 1024;
    socket.subscribe(
        "over-default-bound",
        &format!("query {{ product(id: \"sized-{over_bound_len}\") {{ id name }} }}"),
    );
    let failure = socket.wait_for_operation_failure("over-default-bound");
    assert_eq!(
        failure["payload"]["errors"][0]["extensions"]["code"], "RESPONSE_TOO_LARGE",
        "oversized result must report RESPONSE_TOO_LARGE: {failure}"
    );
    // Also verify the sibling subscription itself can deliver a > 64 KiB event.
    let large_event = "e".repeat(70_000);
    products.quiet.push_live_event(large_event.clone());
    let event = socket.next_message();
    assert_eq!(event["id"], "live");
    assert_eq!(event["type"], "next");
    assert_eq!(
        event["payload"]["data"]["productChanged"]["name"]
            .as_str()
            .map(str::len),
        Some(large_event.len())
    );

    socket.close();
    wait_until("live subscription to stop", || {
        products.quiet.active_ordinals().is_empty()
    });

    // 4. maxClientMessageBytes (16 KiB) still limits client messages exactly as before.
    let mut oversized_client = TestWebSocket::connect_at(router.address, "/api/graphql");
    oversized_client.connection_init();
    let oversized_msg = json!({
        "id": "too-large-client",
        "type": "subscribe",
        "payload": {
            "query": "query { product(id: \"p1\") { id } }",
            "extensions": {"padding": "x".repeat(16_384)}
        }
    });
    let bytes = serde_json::to_vec(&oversized_msg).unwrap();
    assert!(bytes.len() > 16_384);
    let _ = write_websocket_frame(&mut oversized_client.stream, 0x1, &bytes);
    assert_eq!(oversized_client.wait_for_close(), 4400);

    router.stop();
}

#[test]
fn websocket_gateway_at_16mib_maximum_delivers_near_bound_and_refuses_above() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[(WS_MAX_RESULT_BYTES_ENV, "16777216")],
    );
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.subscribe(
        "live",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    wait_until("live subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });

    // Near the 16 MiB maximum is delivered intact.
    let near_max_len = 16 * 1024 * 1024 - 8 * 1024;
    socket.subscribe(
        "near-16m",
        &format!("query {{ product(id: \"sized-{near_max_len}\") {{ id name }} }}"),
    );
    let next = socket.next_message();
    assert_eq!(next["id"], "near-16m");
    assert_eq!(next["type"], "next");
    assert!(next["payload"].get("errors").is_none());
    assert_eq!(
        next["payload"]["data"]["product"]["name"]
            .as_str()
            .map(str::len),
        Some(near_max_len)
    );
    let complete = socket.next_message();
    assert_eq!(complete["id"], "near-16m");
    assert_eq!(complete["type"], "complete");

    // Over the 16 MiB maximum is refused with RESPONSE_TOO_LARGE while sibling keeps running.
    let over_max_len = 16 * 1024 * 1024 + 8 * 1024;
    socket.subscribe(
        "over-16m",
        &format!("query {{ product(id: \"sized-{over_max_len}\") {{ id name }} }}"),
    );
    let failure = socket.wait_for_operation_failure("over-16m");
    assert_eq!(
        failure["payload"]["errors"][0]["extensions"]["code"], "RESPONSE_TOO_LARGE",
        "result above 16 MiB maximum must report RESPONSE_TOO_LARGE: {failure}"
    );

    products.quiet.push_live_event("after-16m");
    let event = socket.next_message();
    assert_eq!(event["id"], "live", "{event}");
    assert_eq!(event["type"], "next", "{event}");
    assert_eq!(
        event["payload"]["data"]["productChanged"]["name"],
        "after-16m"
    );

    socket.close();
    router.stop();
}

#[test]
fn websocket_oversized_subscription_event_and_projected_oneshot_preserve_sibling_subscriptions() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[(WS_MAX_RESULT_BYTES_ENV, "262144")],
    );
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.subscribe(
        "sibling",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    wait_until("sibling subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });
    products.quiet.push_live_event("baseline");
    let baseline = socket.wait_for_operation_message("sibling", "next");
    assert_eq!(
        baseline["payload"]["data"]["productChanged"]["name"],
        "baseline"
    );

    // 1. Subscription event over the configured 256 KiB bound (between 256 KiB and the
    //    256 KiB + 64 KiB internal frame buffer ceiling): only that subscription fails with
    //    RESPONSE_TOO_LARGE, and the sibling subscription keeps receiving events.
    reviews.set_review_body_len(256 * 1024 + 8 * 1024);
    socket.subscribe(
        "sub-over-bound",
        "subscription { productChanged(id: \"p1\") { id name reviews { body } } }",
    );
    let sub_err = socket.next_message();
    assert_eq!(
        sub_err["id"], "sub-over-bound",
        "unexpected reply: {sub_err}"
    );
    assert_eq!(
        sub_err["type"], "error",
        "oversized subscription event must end with protocol error: {sub_err}"
    );
    assert_eq!(
        sub_err["payload"][0]["extensions"]["code"], "RESPONSE_TOO_LARGE",
        "oversized subscription event must fail with RESPONSE_TOO_LARGE: {sub_err}"
    );
    products.quiet.push_live_event("after-sub-over-bound");
    let after_bound = socket.next_message();
    assert_eq!(after_bound["id"], "sibling", "{after_bound}");
    assert_eq!(after_bound["type"], "next", "{after_bound}");
    assert_eq!(
        after_bound["payload"]["data"]["productChanged"]["name"],
        "after-sub-over-bound"
    );

    // 2. Subscription event above the 256 KiB + 64 KiB internal frame buffer ceiling: drained on
    //    the fly without resetting the internal connection, answered with RESPONSE_TOO_LARGE for
    //    that subscription only, and the sibling subscription keeps receiving events.
    reviews.set_review_body_len(512 * 1024);
    socket.subscribe(
        "sub-over-ceiling",
        "subscription { productChanged(id: \"p1\") { id name reviews { body } } }",
    );
    let sub_drain_err = socket.next_message();
    assert_eq!(
        sub_drain_err["id"], "sub-over-ceiling",
        "unexpected reply: {sub_drain_err}"
    );
    assert_eq!(
        sub_drain_err["type"], "error",
        "subscription event above internal ceiling must end with protocol error: {sub_drain_err}"
    );
    assert_eq!(
        sub_drain_err["payload"][0]["extensions"]["code"], "RESPONSE_TOO_LARGE",
        "subscription event above internal frame ceiling must fail with RESPONSE_TOO_LARGE: {sub_drain_err}"
    );
    products.quiet.push_live_event("after-sub-over-ceiling");
    let after_ceiling = socket.next_message();
    assert_eq!(after_ceiling["id"], "sibling", "{after_ceiling}");
    assert_eq!(after_ceiling["type"], "next", "{after_ceiling}");
    assert_eq!(
        after_ceiling["payload"]["data"]["productChanged"]["name"],
        "after-sub-over-ceiling"
    );

    // 3. One-shot whose raw subgraph data is below 256 KiB (passing the approximate pre-projection
    //    early refusal) while projection adds __typename aliases pushing the real response over
    //    256 KiB: answered with RESPONSE_TOO_LARGE + complete, and the sibling subscription keeps
    //    receiving events without closing the socket with 1011.
    let pad = "a".repeat(220);
    let mut aliases = String::new();
    for idx in 0..40 {
        use std::fmt::Write as _;
        let _ = write!(aliases, " projected_typename_{pad}_{idx:02}: __typename");
    }
    let projected_query =
        format!("query {{ product(id: \"sized-255000\") {{ id name{aliases} }} }}");
    socket.subscribe("oneshot-projected", &projected_query);
    let oneshot_next = socket.next_message();
    assert_eq!(
        oneshot_next["id"], "oneshot-projected",
        "unexpected reply: {oneshot_next}"
    );
    assert_eq!(
        oneshot_next["type"], "next",
        "projected one-shot over 256 KiB must return next error: {oneshot_next}"
    );
    assert_eq!(
        oneshot_next["payload"]["errors"][0]["extensions"]["code"], "RESPONSE_TOO_LARGE",
        "projected one-shot over 256 KiB must fail with RESPONSE_TOO_LARGE: {oneshot_next}"
    );
    let oneshot_complete = socket.next_message();
    assert_eq!(oneshot_complete["id"], "oneshot-projected");
    assert_eq!(oneshot_complete["type"], "complete");

    products.quiet.push_live_event("after-projected-oneshot");
    let after_oneshot = socket.next_message();
    assert_eq!(after_oneshot["id"], "sibling", "{after_oneshot}");
    assert_eq!(after_oneshot["type"], "next", "{after_oneshot}");
    assert_eq!(
        after_oneshot["payload"]["data"]["productChanged"]["name"],
        "after-projected-oneshot"
    );

    // 4. Earlier valid events pushed on a subscription immediately before an
    //    oversized event are delivered in order before the terminal
    //    RESPONSE_TOO_LARGE error.
    products.quiet.push_live_event("queued-before-oversized-1");
    products.quiet.push_live_event("queued-before-oversized-2");
    products
        .quiet
        .push_live_event("z".repeat(256 * 1024 + 8 * 1024));
    for expected in ["queued-before-oversized-1", "queued-before-oversized-2"] {
        let queued = socket.next_message();
        assert_eq!(queued["id"], "sibling", "{queued}");
        assert_eq!(
            queued["type"], "next",
            "earlier valid event {expected} must be delivered before RESPONSE_TOO_LARGE: {queued}"
        );
        assert_eq!(
            queued["payload"]["data"]["productChanged"]["name"],
            expected
        );
    }
    let trailing_oversized = socket.next_message();
    assert_eq!(trailing_oversized["id"], "sibling", "{trailing_oversized}");
    assert_eq!(
        trailing_oversized["type"], "error",
        "oversized event after queued valid events must end with error: {trailing_oversized}"
    );
    assert_eq!(
        trailing_oversized["payload"][0]["extensions"]["code"], "RESPONSE_TOO_LARGE",
        "oversized event after queued valid events must fail with RESPONSE_TOO_LARGE: {trailing_oversized}"
    );

    socket.close();
    router.stop();
}

#[test]
fn websocket_non_reading_client_cannot_buffer_past_connection_budget() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[
            (WS_MAX_OPERATIONS_PER_CONNECTION_ENV, "32"),
            (WS_BROADCAST_CAPACITY_ENV, "128"),
            (WS_SUBGRAPH_BUFFER_CAPACITY_ENV, "128"),
            (WS_MAX_RESULT_BYTES_ENV, "262144"),
        ],
    );
    router.wait_until_ready();

    // A non-reading client subscribed to a burst of 80 x 255 KiB events (~20 MiB total, bounded
    // in test memory; 80 < 128 frame cap so frame-count limits cannot fire) exceeds default Linux
    // loopback TCP buffer limits plus the configured 256 KiB + 64 KiB per-connection byte budget
    // (a host tuned with larger kernel buffers would need a bigger burst). Waiting on upstream
    // subscription cancellation confirms deterministically that the gateway tripped
    // SUBSCRIPTION_CONTINUITY_LOST (or close code 1008) before the client drains. Because
    // subscriptions gate on the byte budget alone (not the 16 KiB socket watermark), this test
    // fails if the byte budget is removed.
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.subscribe(
        "stalled-sub",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    wait_until("stalled subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });

    const TOTAL_EVENTS: usize = 80;
    const EVENT_BYTES: usize = 256 * 1024 - 1024;
    let payload = "m".repeat(EVENT_BYTES);
    for _ in 0..TOTAL_EVENTS {
        products.quiet.push_live_event(payload.clone());
    }
    wait_until(
        "gateway budget overflow to cancel stalled subscription upstream",
        || products.quiet.active_ordinals().is_empty(),
    );

    socket
        .stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set drain read timeout");
    let mut delivered_events = 0_usize;
    let mut continuity_lost = false;
    let mut closed = false;
    while delivered_events < TOTAL_EVENTS {
        match read_websocket_frame(&mut socket.stream) {
            Ok((0x1, frame)) => {
                let message: Value = serde_json::from_slice(&frame).expect("WS JSON frame");
                match message["type"].as_str() {
                    Some("next") => delivered_events += 1,
                    Some("error")
                        if message["payload"][0]["extensions"]["code"]
                            == "SUBSCRIPTION_CONTINUITY_LOST" =>
                    {
                        continuity_lost = true;
                        break;
                    }
                    _ => {}
                }
            }
            Ok((0x8, _)) | Err(_) => {
                closed = true;
                break;
            }
            Ok((0x9, ping)) => {
                let _ = write_websocket_frame(&mut socket.stream, 0xA, &ping);
            }
            Ok(_) => {}
        }
    }

    assert!(
        continuity_lost || closed,
        "non-reading client must receive SUBSCRIPTION_CONTINUITY_LOST or close (delivered={delivered_events})"
    );
    assert!(
        delivered_events < TOTAL_EVENTS,
        "gateway must not buffer all {TOTAL_EVENTS} MiB for a non-reading client (delivered={delivered_events}, continuity_lost={continuity_lost}, closed={closed})"
    );
    // Router remains healthy for other callers.
    let healthy = router.graphql_at(
        "/api/graphql",
        json!({"query": "query { product(id: \"p1\") { id } }"}),
        &[("authorization", "Bearer product-events")],
    );
    assert_eq!(healthy["data"]["product"]["id"], "p1");

    router.stop();
}

#[test]
fn websocket_small_oneshot_after_large_oneshot_succeeds_for_normal_reader() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[
            (WS_MAX_OPERATIONS_PER_CONNECTION_ENV, "32"),
            (WS_MAX_RESULT_BYTES_ENV, "12582912"),
        ],
    );
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();

    // 1. Repeatedly send a 512 KiB one-shot immediately followed by a small one-shot on the same
    //    socket while reading normally.
    const LARGE_BYTES: usize = 512 * 1024;
    let large_query = format!("query {{ product(id: \"sized-{LARGE_BYTES}\") {{ id name }} }}");
    let small_query = "query { product(id: \"p1\") { id name } }";
    for round in 0..3 {
        let large_id = format!("large-{round}");
        let small_id = format!("small-{round}");
        socket.subscribe(&large_id, &large_query);
        socket.subscribe(&small_id, small_query);

        let mut saw_large = false;
        let mut saw_small = false;
        let mut completed = 0_usize;
        while completed < 2 {
            let msg = socket.next_message();
            match (msg["id"].as_str(), msg["type"].as_str()) {
                (Some(id), Some("next")) if id == large_id => {
                    assert!(
                        msg["payload"].get("errors").is_none(),
                        "round {round} large one-shot must succeed: {msg}"
                    );
                    assert_eq!(
                        msg["payload"]["data"]["product"]["name"]
                            .as_str()
                            .map(str::len),
                        Some(LARGE_BYTES)
                    );
                    saw_large = true;
                }
                (Some(id), Some("next")) if id == small_id => {
                    assert!(
                        msg["payload"].get("errors").is_none(),
                        "round {round} small one-shot after large one-shot must not fail: {msg}"
                    );
                    assert_eq!(msg["payload"]["data"]["product"]["id"], "p1");
                    saw_small = true;
                }
                (_, Some("complete")) => completed += 1,
                _ => panic!("round {round} unexpected WebSocket message: {msg}"),
            }
        }
        assert!(
            saw_large && saw_small,
            "round {round} missing one-shot reply"
        );
    }

    // 2. Regression guard against reinstating ntex's ~16 KiB write-watermark check on the
    //    one-shot gate: hold a small one-shot at the subgraph slow gate, then send an 11 MiB
    //    one-shot (inside the 12 MiB + 64 KiB budget, above Linux's maximum loopback TCP buffer)
    //    without reading so >= 1 MiB stays unsent in the gateway write buffer (well above the
    //    16 KiB watermark). Releasing the small one-shot while the client is paused must still
    //    deliver it without RESPONSE_BUFFER_EXCEEDED because remaining budget exceeds 1 MiB.
    socket.subscribe(
        "small-under-backpressure",
        "query { product(id: \"slow\") { id name } }",
    );
    products.slow_gate.wait_for_started();

    const BACKPRESSURE_LARGE_BYTES: usize = 11 * 1024 * 1024;
    socket.subscribe(
        "large-backpressure",
        &format!("query {{ product(id: \"sized-{BACKPRESSURE_LARGE_BYTES}\") {{ id name }} }}"),
    );
    socket
        .stream
        .set_nonblocking(true)
        .expect("set nonblocking for peek");
    wait_until("11 MiB one-shot to fill public socket buffer", || {
        let mut probe = [0_u8; 1];
        matches!(socket.stream.peek(&mut probe), Ok(1))
    });
    socket
        .stream
        .set_nonblocking(false)
        .expect("restore blocking mode");

    products.release_slow_request();
    // Kept: allow the small released one-shot to reach the gateway one-shot gate while the
    // 11 MiB frame remains unread in the socket write buffer.
    thread::sleep(Duration::from_millis(250));

    let mut saw_bp_large = false;
    let mut saw_bp_small = false;
    let mut bp_completed = 0_usize;
    while bp_completed < 2 {
        let msg = socket.next_message();
        match (msg["id"].as_str(), msg["type"].as_str()) {
            (Some("large-backpressure"), Some("next")) => {
                assert!(
                    msg["payload"].get("errors").is_none(),
                    "large one-shot under backpressure must succeed: {msg}"
                );
                assert_eq!(
                    msg["payload"]["data"]["product"]["name"]
                        .as_str()
                        .map(str::len),
                    Some(BACKPRESSURE_LARGE_BYTES)
                );
                saw_bp_large = true;
            }
            (Some("small-under-backpressure"), Some("next")) => {
                assert!(
                    msg["payload"].get("errors").is_none(),
                    "small one-shot within budget under write backpressure must not fail with RESPONSE_BUFFER_EXCEEDED: {msg}"
                );
                assert_eq!(msg["payload"]["data"]["product"]["id"], "slow");
                saw_bp_small = true;
            }
            (Some("large-backpressure" | "small-under-backpressure"), Some("complete")) => {
                bp_completed += 1;
            }
            _ => panic!("unexpected backpressure WebSocket message: {msg}"),
        }
    }
    assert!(
        saw_bp_large && saw_bp_small,
        "missing reply in write-backpressure one-shot check"
    );

    socket.close();
    router.stop();
}

#[test]
fn websocket_sibling_subscription_survives_brief_read_pause_during_large_oneshot() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[
            (WS_MAX_OPERATIONS_PER_CONNECTION_ENV, "32"),
            (WS_MAX_RESULT_BYTES_ENV, "6291456"),
        ],
    );
    router.wait_until_ready();

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.subscribe(
        "sibling",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    wait_until("sibling subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });
    products.quiet.push_live_event("baseline");
    let baseline = socket.next_message();
    assert_eq!(baseline["id"], "sibling");
    assert_eq!(
        baseline["payload"]["data"]["productChanged"]["name"],
        "baseline"
    );

    // Send a 5 MiB one-shot inside the configured 6 MiB + 64 KiB budget (exceeding the ~4 MiB
    // loopback TCP buffer so ~1 MiB stays unsent in the gateway, well above ntex's ~16 KiB
    // write watermark), pause reading briefly while a sibling subscription event arrives, then
    // resume reading: the sibling subscription keeps receiving events without
    // SUBSCRIPTION_CONTINUITY_LOST.
    const ONESHOT_BYTES: usize = 5 * 1024 * 1024;
    socket.subscribe(
        "large-oneshot",
        &format!("query {{ product(id: \"sized-{ONESHOT_BYTES}\") {{ id name }} }}"),
    );
    socket
        .stream
        .set_nonblocking(true)
        .expect("set nonblocking for peek");
    wait_until("5 MiB one-shot to start filling public socket", || {
        let mut probe = [0_u8; 1];
        matches!(socket.stream.peek(&mut probe), Ok(1))
    });
    socket
        .stream
        .set_nonblocking(false)
        .expect("restore blocking mode");
    // Kept: intentional brief read pause while the 5 MiB one-shot sits unread in the socket
    // buffer (~1 MiB unsent in gateway) and a sibling event arrives.
    products.quiet.push_live_event("during-pause");
    thread::sleep(Duration::from_millis(300));

    let mut saw_oneshot_data = false;
    let mut saw_oneshot_complete = false;
    let mut saw_during = false;
    while !(saw_oneshot_data && saw_oneshot_complete && saw_during) {
        let msg = socket.next_message();
        match (msg["id"].as_str(), msg["type"].as_str()) {
            (Some("large-oneshot"), Some("next")) => {
                assert!(msg["payload"].get("errors").is_none(), "{msg}");
                assert_eq!(
                    msg["payload"]["data"]["product"]["name"]
                        .as_str()
                        .map(str::len),
                    Some(ONESHOT_BYTES)
                );
                saw_oneshot_data = true;
            }
            (Some("large-oneshot"), Some("complete")) => saw_oneshot_complete = true,
            (Some("sibling"), Some("next")) => {
                assert_eq!(
                    msg["payload"]["data"]["productChanged"]["name"],
                    "during-pause"
                );
                saw_during = true;
            }
            _ => panic!("sibling subscription must survive brief read pause, got: {msg}"),
        }
    }

    products.quiet.push_live_event("after-pause");
    let after = socket.next_message();
    assert_eq!(after["id"], "sibling", "{after}");
    assert_eq!(after["type"], "next", "{after}");
    assert_eq!(
        after["payload"]["data"]["productChanged"]["name"],
        "after-pause"
    );

    socket.close();
    router.stop();
}

#[test]
fn websocket_oneshot_exceeding_remaining_connection_budget_gets_buffer_exceeded() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    products.quiet.enabled.store(true, Ordering::Release);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let reviews_sdl = LoopbackSdl::start(REVIEWS);
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        authenticated_product_operations(false),
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let (mut router, admin_address) = TestRouter::spawn_authenticated_mode_with_env_and_admin(
        "auth-subscriptions",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[
            (WS_MAX_OPERATIONS_PER_CONNECTION_ENV, "32"),
            (WS_BROADCAST_CAPACITY_ENV, "32"),
            (WS_SUBGRAPH_BUFFER_CAPACITY_ENV, "32"),
            (WS_MAX_RESULT_BYTES_ENV, "12582912"),
        ],
    );
    router.wait_until_ready();

    let graphql_errors_total = || -> u64 {
        let response = raw_http(
            admin_address,
            "GET",
            "/_router/metrics",
            &[("authorization", "Bearer admin")],
            None,
        )
        .expect("admin metrics endpoint should respond");
        assert_eq!(response.status, 200);
        let metrics: Value = serde_json::from_slice(&response.body).expect("metrics JSON");
        metrics["router_graphql_errors_total"]
            .as_u64()
            .expect("router_graphql_errors_total counter")
    };

    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init();
    socket.subscribe(
        "sub",
        "subscription { productChanged(id: \"p1\") { id name } }",
    );
    wait_until("subscription to start", || {
        products.quiet.active_ordinals() == [1]
    });
    products.quiet.push_live_event("baseline");
    let baseline = socket.next_message();
    assert_eq!(baseline["id"], "sub");
    assert_eq!(
        baseline["payload"]["data"]["productChanged"]["name"],
        "baseline"
    );

    // Start an 11 MiB one-shot (valid under the configured 12 MiB result bound) and hold it at
    // the subgraph while pushing an 11.5 MiB subscription fill event to this non-reading client.
    // The 11.5 MiB fill event exceeds default Linux loopback TCP buffer limits (a host tuned with
    // larger kernel buffers would need a bigger fill), leaving >= 1.5 MiB unsent in the gateway
    // write buffer. Waiting on `TcpStream::peek` confirms deterministically that the gateway has
    // already written the fill frame into the public socket. Releasing the 11 MiB one-shot then
    // pushes combined buffered bytes past the 12 MiB + 64 KiB budget, and polling
    // `/_router/metrics` for `router_graphql_errors_total` waits deterministically until the
    // gateway records the `RESPONSE_BUFFER_EXCEEDED` refusal before the client drains. Removing
    // the one-shot budget gate causes this test to fail because the error counter never increments
    // and the 11 MiB payload is delivered instead.
    const ONESHOT_BYTES: usize = 11 * 1024 * 1024;
    socket.subscribe(
        "over-budget-oneshot",
        &format!("query {{ product(id: \"slow-sized-{ONESHOT_BYTES}\") {{ id name }} }}"),
    );
    products.slow_gate.wait_for_started();

    const FILL_EVENT_BYTES: usize = 11 * 1024 * 1024 + 512 * 1024;
    products.quiet.push_live_event("f".repeat(FILL_EVENT_BYTES));
    socket
        .stream
        .set_nonblocking(true)
        .expect("set nonblocking for peek");
    wait_until("11.5 MiB fill event to reach public socket buffer", || {
        let mut probe = [0_u8; 1];
        matches!(socket.stream.peek(&mut probe), Ok(1))
    });
    socket
        .stream
        .set_nonblocking(false)
        .expect("restore blocking mode");

    let errors_before = graphql_errors_total();
    products.release_slow_request();
    wait_until(
        "gateway to record RESPONSE_BUFFER_EXCEEDED for over-budget one-shot",
        || graphql_errors_total() > errors_before,
    );

    socket
        .stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set drain timeout");
    let mut sub_events_seen = 0_usize;
    let mut saw_buffer_exceeded = false;
    let mut saw_oneshot_complete = false;
    loop {
        match read_websocket_frame(&mut socket.stream) {
            Ok((0x1, frame)) => {
                let message: Value = serde_json::from_slice(&frame).expect("WS JSON frame");
                if message["id"] == "sub" && message["type"] == "next" {
                    sub_events_seen += 1;
                } else if message["id"] == "over-budget-oneshot" {
                    match message["type"].as_str() {
                        Some("next") => {
                            let code =
                                message["payload"]["errors"][0]["extensions"]["code"].as_str();
                            assert_eq!(
                                code,
                                Some("RESPONSE_BUFFER_EXCEEDED"),
                                "one-shot exceeding remaining budget must return RESPONSE_BUFFER_EXCEEDED (sub_events_seen={sub_events_seen}, errors={:?}, has_data={})",
                                message["payload"].get("errors"),
                                message["payload"].get("data").is_some(),
                            );
                            saw_buffer_exceeded = true;
                        }
                        Some("complete") => {
                            saw_oneshot_complete = true;
                            break;
                        }
                        _ => panic!("unexpected frame for over-budget-oneshot: {message}"),
                    }
                }
            }
            Ok((0x9, ping)) => {
                let _ = write_websocket_frame(&mut socket.stream, 0xA, &ping);
            }
            Ok((0x8, _)) | Err(_) => break,
            Ok(_) => {}
        }
    }
    assert!(
        saw_buffer_exceeded && saw_oneshot_complete,
        "expected RESPONSE_BUFFER_EXCEEDED + complete for over-budget one-shot (saw_buffer_exceeded={saw_buffer_exceeded}, saw_oneshot_complete={saw_oneshot_complete})"
    );

    socket.close();
    router.stop();
}
