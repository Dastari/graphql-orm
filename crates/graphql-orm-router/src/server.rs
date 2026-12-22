use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    net::TcpListener,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use futures::future::try_join_all;
use hive_router::config::HiveRouterConfig;
use hive_router::{
    GraphQLError, PlanExecutionOutput, PluginRegistry, RouterAppState, RouterPaths,
    background_tasks,
    ntex::{service::apply, web},
    pipeline::request_identifiers::RequestIdentifiersService,
    plugins::{
        hooks::{
            on_execute::{OnExecuteStartHookPayload, OnExecuteStartHookResult},
            on_graphql_analysis::{OnGraphqlAnalysisHookPayload, OnGraphqlAnalysisHookResult},
            on_graphql_error::{OnGraphQLErrorHookPayload, OnGraphQLErrorHookResult},
            on_graphql_parse::{OnGraphQLParseHookResult, OnGraphQLParseStartHookPayload},
            on_graphql_validation::{
                OnGraphQLValidationStartHookPayload, OnGraphQLValidationStartHookResult,
            },
            on_http_request::{
                OnHttpRequestHookFuture, OnHttpRequestHookPayload, OnHttpRequestHookResult,
            },
            on_plugin_init::{OnPluginInitPayload, OnPluginInitResult},
            on_query_plan::{OnQueryPlanStartHookPayload, OnQueryPlanStartHookResult},
            on_subgraph_execute::{
                OnSubgraphExecuteStartHookPayload, OnSubgraphExecuteStartHookResult,
            },
            on_subgraph_http_request::{
                OnSubgraphHttpRequestHookPayload, OnSubgraphHttpRequestHookResult,
            },
        },
        plugin_trait::{
            CacheHint, EndHookPayload, FromGraphQLErrorsToResponse, RouterPlugin, StartHookPayload,
        },
        plugins_service::PluginService,
    },
    sonic_rs::JsonContainerTrait,
    tokio::sync::Semaphore,
};
use reqwest::{Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::VariableResolution;
use crate::cache_memory::CacheMemory;
use crate::containment::{INTERNAL_ERROR, OutermostLayer, contain, contain_now};
use crate::continuation::{ContinuationClient, ContinuationError, Invocation, SharedExecutor};
use crate::document_limits::{DocumentLimits, DocumentRefusal, DocumentSchema, ErrorLimit};
use crate::{
    AuthenticatedPrincipal, AuthenticationProvider, RouterConfig, RouterError, RouterErrorKind,
    ScopeMatcher,
    admin::{AdminRuntime, build_admin_server},
    byte_route::{ByteRouteMiddleware, ByteRouteRuntime},
    drain::{self, Drain},
    federation::ActiveGraph,
    lifecycle::{FetchLimits, GraphLifecycle, RouterHandle, fetch_initial},
    plan_limits::refusal_before_planning,
    subgraph_errors::{SubgraphErrorLogger, SubgraphErrorMasker, record_client_operation_name},
    subscriptions::{
        INTERNAL_SUBSCRIPTION_CONNECTION_HEADER, INTERNAL_SUBSCRIPTION_HEADER,
        INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION, InternalConnectionContinuity,
        InternalSubscriptionEndpoint, SubscriptionGateway, websocket_index,
    },
    transport::{AFFINITY, DisconnectGuard, LOAD_BALANCING, listener_config},
};

const STATIC_GRAPH_PLUGIN: &str = "graphql-orm-router-static-graph";
static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);
/// One-shot handoff of each prepared runtime into its Hive plugin.
///
/// Hive builds plugins from serialisable configuration only, so the plugin
/// config carries a process-unique `runtime_id` and `on_plugin_init` removes
/// the matching entry. The startup guard removes any unclaimed runtime on
/// failure or cancellation.
static PLUGIN_RUNTIMES: OnceLock<Mutex<BTreeMap<u64, PluginRuntime>>> = OnceLock::new();

/// Prepares and runs a router on its owned Ntex runtime.
///
/// Call it from a thread that is not running an asynchronous runtime. Embedders
/// that already manage an Ntex runtime can instead await
/// [`RouterConfig::prepare`] and [`PreparedRouter::run`] directly. It must be
/// Ntex 4, which this crate is built with. On any other runtime the `run`
/// methods return [`RouterErrorKind::Runtime`]; `prepare` needs only Tokio.
pub fn run(config: RouterConfig) -> Result<(), RouterError> {
    run_on_owned_runtime(config, None)
}

/// Runs a router using an already-bound public TCP listener.
///
/// The listener's actual address replaces the configured public address before
/// preparation, including subscription endpoint validation. Ownership transfers
/// to the server without releasing or rebinding the port. The listener is made
/// nonblocking; preparation failure drops it. Administrative listeners still use
/// the configured address. This function owns the Ntex runtime like [`run`].
///
/// ```no_run
/// let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
/// let config = graphql_orm_router::RouterConfig::new(listener.local_addr()?);
/// graphql_orm_router::run_with_listener(config, listener)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn run_with_listener(
    mut config: RouterConfig,
    listener: TcpListener,
) -> Result<(), RouterError> {
    config.listener = listener.local_addr().map_err(|error| {
        RouterError::new(
            RouterErrorKind::Server,
            format!("failed to read public listener address: {error}"),
        )
    })?;
    listener.set_nonblocking(true).map_err(|error| {
        RouterError::new(
            RouterErrorKind::Server,
            format!("failed to configure public listener: {error}"),
        )
    })?;
    run_on_owned_runtime(config, Some(listener))
}

fn run_on_owned_runtime(
    config: RouterConfig,
    listener: Option<TcpListener>,
) -> Result<(), RouterError> {
    #[cfg(target_family = "unix")]
    let process_signals = ProcessSignals::install()?;

    let system = hive_router::ntex::rt::System::build().name("graphql-orm-router");
    #[cfg(not(target_family = "unix"))]
    let system = system.enable_signals();

    let result = system
        .build(hive_router::ntex::rt::DefaultRuntime)
        .block_on(async move {
            #[cfg(target_family = "unix")]
            // A dropped sender means the signal thread ended; shut down too.
            let shutdown = async move {
                let _ = process_signals.receiver.await;
            };
            #[cfg(not(target_family = "unix"))]
            let shutdown = async {
                // Closing the signal source also ends the runtime.
                let _ = hive_router::ntex::rt::signals::signal().await;
            };

            config
                .prepare()
                .await?
                .run_until_shutdown_on_listener(shutdown, listener)
                .await
        });

    #[cfg(target_family = "unix")]
    {
        process_signals.handle.close();
        if process_signals.thread.join().is_err() {
            tracing::warn!("the process signal thread panicked during shutdown");
        }
    }
    result
}

#[cfg(target_family = "unix")]
struct ProcessSignals {
    receiver: futures::channel::oneshot::Receiver<()>,
    handle: signal_hook::iterator::Handle,
    thread: std::thread::JoinHandle<()>,
}

#[cfg(target_family = "unix")]
impl ProcessSignals {
    fn install() -> Result<Self, RouterError> {
        use signal_hook::{
            consts::signal::{SIGINT, SIGQUIT, SIGTERM},
            iterator::Signals,
        };

        let mut signals = Signals::new([SIGINT, SIGQUIT, SIGTERM]).map_err(|error| {
            RouterError::new(
                RouterErrorKind::Runtime,
                format!("failed to install process signal handlers: {error}"),
            )
        })?;
        let handle = signals.handle();
        let close_on_error = handle.clone();
        let (sender, receiver) = futures::channel::oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("graphql-orm-router-signals".to_owned())
            .spawn(move || {
                // A send fails only when the runtime already stopped listening.
                if signals.forever().next().is_some() {
                    let _ = sender.send(());
                }
            })
            .map_err(|error| {
                close_on_error.close();
                RouterError::new(
                    RouterErrorKind::Runtime,
                    format!("failed to start process signal listener: {error}"),
                )
            })?;
        Ok(Self {
            receiver,
            handle,
            thread,
        })
    }
}

/// Public identity of one complete executable graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveGraphIdentity {
    version: u64,
    fingerprint: String,
}

impl ActiveGraphIdentity {
    /// Monotonic process-local graph version, starting at one.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// SHA-256 identity of the normalized executable supergraph.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

impl From<&ActiveGraph> for ActiveGraphIdentity {
    fn from(graph: &ActiveGraph) -> Self {
        Self {
            version: graph.version,
            fingerprint: graph.fingerprint.clone(),
        }
    }
}

/// A fully fetched, composed, and executable static graph ready to bind.
pub struct PreparedRouter {
    config: RouterConfig,
    private_app: Arc<OnceLock<RouterAppState>>,
    private_origins: Mutex<HashMap<url::Origin, Arc<Semaphore>>>,
    lifecycle: Arc<GraphLifecycle>,
    byte_routes: Option<Arc<ByteRouteRuntime>>,
    identity: ActiveGraphIdentity,
    composition_warnings: Vec<String>,
    cache_memory: Arc<CacheMemory>,
    drain: Drain,
}

/// The host awaited the router on a runtime it cannot use.
fn unsupported_host_runtime(found: &str) -> RouterError {
    RouterError::new(
        RouterErrorKind::Runtime,
        format!(
            "{found}; a host that awaits the router itself must do so on an ntex 4 system, \
             so move its own `ntex` dependency to 4, or call `graphql_orm_router::run` \
             from a thread that is not running an async runtime"
        ),
    )
}

impl RouterConfig {
    /// Fetches every configured SDL and builds the complete graph without
    /// opening the public listener.
    ///
    /// Fails with [`RouterErrorKind::Runtime`] outside a Tokio runtime. An
    /// Ntex 4 system provides one.
    pub async fn prepare(self) -> Result<PreparedRouter, RouterError> {
        PreparedRouter::prepare(self).await
    }
}

impl PreparedRouter {
    async fn prepare(config: RouterConfig) -> Result<Self, RouterError> {
        let config = config.validate()?;
        // Nothing here needs an Ntex system, so a plain Tokio host can check
        // its graph. An Ntex 3 host may have no Tokio runtime at all.
        if hive_router::tokio::runtime::Handle::try_current().is_err() {
            return Err(unsupported_host_runtime("no Tokio runtime is running"));
        }
        if let Some(provider) = &config.authentication {
            provider.initialize().await.map_err(|error| {
                RouterError::new(
                    RouterErrorKind::Runtime,
                    format!("authentication provider failed to initialize: {error}"),
                )
            })?;
        }
        if let Some(provider) = config
            .admin
            .as_ref()
            .and_then(|admin| admin.authentication.as_ref())
        {
            provider.initialize().await.map_err(|error| {
                RouterError::new(
                    RouterErrorKind::Runtime,
                    format!("administrative authentication provider failed to initialize: {error}"),
                )
            })?;
        }
        let mut client = Client::builder()
            .redirect(Policy::none())
            .timeout(config.schema_fetch_timeout);
        if !config.use_environment_proxy {
            client = client.no_proxy();
        }
        let client = client.build().map_err(|error| {
            RouterError::new(
                RouterErrorKind::InvalidConfiguration,
                format!("failed to construct the schema client: {error}"),
            )
        })?;
        let fetch_limits = FetchLimits {
            max_sdl_bytes: config.max_sdl_bytes,
            max_descriptor_bytes: config.max_descriptor_bytes,
            max_extension_payload_bytes: config.max_extension_payload_bytes,
        };
        let fetched = try_join_all(
            config
                .subgraphs
                .iter()
                .map(|subgraph| fetch_initial(&client, subgraph, fetch_limits)),
        )
        .await?;
        let lifecycle = GraphLifecycle::new(
            &config.subgraphs,
            fetched,
            client,
            fetch_limits,
            config.schema_refresh_attempts,
            config.schema_refresh_retry_delay,
            config.schema_poll_interval,
            config.authentication.is_some(),
            config.subscriptions.is_some(),
            build_graph_options(&config)?,
            config.node_lookup.clone(),
        )?;
        let byte_routes = ByteRouteRuntime::new(
            &config.byte_routes,
            config.authentication.clone(),
            &lifecycle.metrics(),
        )?;
        let active = lifecycle.load();
        let graph = &active.graph;
        let identity = ActiveGraphIdentity::from(graph.as_ref());
        let composition_warnings = graph
            .warnings
            .iter()
            .map(|warning| warning.message.clone())
            .collect();
        Ok(Self {
            config,
            private_app: Arc::default(),
            private_origins: Mutex::default(),
            lifecycle,
            byte_routes,
            identity,
            composition_warnings,
            cache_memory: Arc::default(),
            drain: Drain::default(),
        })
    }

    /// Opt into private paged queries for one trusted static subgraph.
    ///
    /// Give this capability only to trusted in-process code. The router must
    /// have a bearer provider and the endpoint must implement the private
    /// exchange documented in the router README. Calls require a running router.
    pub fn continuation_client(
        &self,
        subgraph: &str,
    ) -> Result<ContinuationClient, ContinuationError> {
        let client = ContinuationClient::new(
            &self.config,
            subgraph,
            Arc::downgrade(&self.private_app),
            crate::deadlines::DeadlineLayer::ordinary_only(&self.config, self.lifecycle.metrics()),
            self.drain.clone(),
        )?;
        self.private_origins
            .lock()
            .map_err(|_| ContinuationError)?
            .entry(client.origin())
            .or_insert_with(|| {
                Arc::new(Semaphore::new(
                    self.config.max_subgraph_connections_per_host,
                ))
            });
        Ok(client)
    }

    /// Returns the identity selected only after complete startup validation.
    pub fn active_graph(&self) -> &ActiveGraphIdentity {
        &self.identity
    }

    /// Returns non-fatal composition warnings produced during preparation.
    pub fn composition_warnings(&self) -> &[String] {
        &self.composition_warnings
    }

    /// Returns a process-local lifecycle handle that remains valid while the
    /// prepared router runs.
    pub fn handle(&self) -> RouterHandle {
        RouterHandle::new(self.lifecycle.clone())
    }

    /// Returns true because preparation publishes only a complete executable
    /// graph and fails instead of constructing an unready value.
    pub fn is_ready(&self) -> bool {
        true
    }

    /// Runs the public GraphQL, liveness, and readiness HTTP server until it
    /// is stopped by the surrounding Ntex runtime.
    ///
    /// This and the other `run` methods fail with [`RouterErrorKind::Runtime`]
    /// unless an Ntex 4 system is running.
    pub async fn run(self) -> Result<(), RouterError> {
        self.run_until_shutdown(futures::future::pending()).await
    }

    /// Runs until a listener fails or `shutdown` resolves, then stops accepting
    /// new work, drains the Ntex servers, stops background tasks, flushes
    /// telemetry, and invokes private engine shutdown hooks.
    pub async fn run_until_shutdown<F>(self, shutdown: F) -> Result<(), RouterError>
    where
        F: Future<Output = ()>,
    {
        self.run_until_shutdown_on_listener(shutdown, None).await
    }

    /// Runs on an already-bound public TCP listener until a listener fails or
    /// `shutdown` resolves.
    ///
    /// The listener's local address must match the configured public listener
    /// address used during preparation (for example, bind `127.0.0.1:0` first
    /// and pass `listener.local_addr()?` to [`RouterConfig::new`]). Ownership
    /// transfers to the server without releasing or rebinding the port.
    pub async fn run_until_shutdown_with_listener<F>(
        self,
        shutdown: F,
        listener: TcpListener,
    ) -> Result<(), RouterError>
    where
        F: Future<Output = ()>,
    {
        let bound_address = listener.local_addr().map_err(|error| {
            RouterError::new(
                RouterErrorKind::Server,
                format!("failed to read public listener address: {error}"),
            )
        })?;
        if bound_address != self.config.listener {
            return Err(RouterError::new(
                RouterErrorKind::InvalidConfiguration,
                format!(
                    "public listener address {bound_address} does not match prepared address {}",
                    self.config.listener
                ),
            ));
        }
        listener.set_nonblocking(true).map_err(|error| {
            RouterError::new(
                RouterErrorKind::Server,
                format!("failed to configure public listener: {error}"),
            )
        })?;
        self.run_until_shutdown_on_listener(shutdown, Some(listener))
            .await
    }

    async fn run_until_shutdown_on_listener<F>(
        self,
        shutdown: F,
        owned_listener: Option<TcpListener>,
    ) -> Result<(), RouterError>
    where
        F: Future<Output = ()>,
    {
        if hive_router::ntex::rt::System::try_current().is_none() {
            return Err(unsupported_host_runtime("no Ntex 4 system is running"));
        }
        hive_router::init_rustls_crypto_provider();
        let runtime_id = NEXT_RUNTIME_ID.fetch_add(1, Ordering::Relaxed);
        let internal_subscription = if self.config.subscriptions.is_some() {
            Some(InternalSubscriptionEndpoint::generate()?)
        } else {
            None
        };
        let subgraph_error_logger =
            Arc::new(SubgraphErrorLogger::new(self.config.subgraph_error_logging));
        let subgraph_error_masking =
            SubgraphErrorMasker::new(self.config.subgraph_error_masking.clone())?;
        let engine_schema = Arc::new(OnceLock::new());
        let runtime = PluginRuntime {
            private_queries: (Arc::weak_count(&self.private_app) != 0).then(|| {
                Arc::new(SharedOrigins {
                    timeout: self.config.subgraph_request_timeout,
                    slots: self
                        .private_origins
                        .into_inner()
                        .unwrap_or_else(|e| e.into_inner()),
                })
            }),
            lifecycle: self.lifecycle.clone(),
            authentication: self.config.authentication.clone(),
            admin_authentication: self
                .config
                .admin
                .as_ref()
                .and_then(|admin| admin.authentication.clone()),
            scope_matcher: self.config.scope_matcher.clone(),
            internal_subscription: internal_subscription.clone(),
            request_limits: self.config.request_limits.clone(),
            introspection: self.config.introspection,
            refusal_outcome: self.config.refusal_outcome,
            subgraph_error_masking,
            subgraph_error_logger: subgraph_error_logger.clone(),
            persisted_documents_enabled: self.config.persisted_documents.is_some(),
            persisted_documents: self.config.persisted_documents.clone(),
            verified_runtimes: Arc::new(VerifiedRuntimeCache::default()),
            engine_schema: engine_schema.clone(),
            cache_memory: self.cache_memory.clone(),
            websocket_early_refusal_bytes: self.config.subscriptions.as_ref().map_or_else(
                || crate::SubscriptionConfig::default().websocket_early_refusal_bytes(),
                crate::SubscriptionConfig::websocket_early_refusal_bytes,
            ),
            strict_persisted_documents: self
                .config
                .persisted_documents
                .as_ref()
                .is_some_and(|documents| documents.strict),
        };
        let hive_config =
            build_hive_config(&self.config, runtime_id, internal_subscription.as_ref())?
                .into_static();
        let mut telemetry =
            hive_router::telemetry::Telemetry::init_global(hive_config).map_err(|error| {
                RouterError::new(
                    RouterErrorKind::Runtime,
                    format!("failed to initialize router telemetry: {error}"),
                )
            })?;
        if let Some(internal) = &internal_subscription {
            internal.continuity.install(&mut telemetry.context);
        }
        if self
            .config
            .telemetry
            .prometheus_listener(self.config.listener)
            .is_some_and(|listener| listener.ip().is_unspecified())
        {
            tracing::warn!(
                "the unauthenticated Prometheus exporter binds every interface; restrict it with network policy"
            );
        }
        if let Some(warning) = crate::byte_route::public_route_warning(&self.config.byte_routes) {
            tracing::warn!("{warning}");
        }
        // The first load ran during preparation, before logging was set up.
        for (provider, authentication) in [
            ("public", self.config.authentication.as_ref()),
            (
                "administrative",
                self.config
                    .admin
                    .as_ref()
                    .and_then(|admin| admin.authentication.as_ref()),
            ),
        ] {
            if authentication.is_some_and(|provider| provider.authority_generation() == Some(0)) {
                tracing::warn!(
                    provider,
                    "starting without a role-scope catalogue; refusing credentials with authorization roles until it loads"
                );
            }
        }
        let mut background_tasks = background_tasks::BackgroundTasksManager::new();
        let configured = {
            let _pending = PendingPluginRuntime::register(runtime_id, runtime);
            hive_router::configure_app_from_config(
                hive_config,
                telemetry.context.clone(),
                &mut background_tasks,
                PluginRegistry::new().register::<StaticGraphPlugin>(),
            )
            .await
        };
        let (shared_state, schema_state) = match configured {
            Ok(configured) => configured,
            Err(error) => {
                background_tasks.shutdown();
                telemetry.graceful_shutdown().await;
                return Err(RouterError::new(
                    RouterErrorKind::Runtime,
                    format!("failed to initialize the executable router: {error}"),
                ));
            }
        };

        engine_schema
            .set(Arc::downgrade(&schema_state))
            .unwrap_or_else(|_| unreachable!("the engine is configured once per router"));

        let logger = subgraph_error_logger.clone();
        background_tasks.register_handle(async move { logger.report_drops().await });
        background_tasks.register_handle(
            self.cache_memory
                .clone()
                .run(shared_state.clone(), schema_state.clone()),
        );

        let listener = self.config.listener;
        let paths = RouterPaths::new(
            self.config.graphql_path.clone(),
            internal_subscription
                .as_ref()
                .map(|endpoint| endpoint.path.clone()),
            None,
        );
        let plugin_paths = paths.clone();
        let deadlines =
            crate::deadlines::DeadlineLayer::new(&self.config, self.lifecycle.metrics());
        let app_state = RouterAppState {
            shared: shared_state.clone(),
            schema: schema_state,
        };
        let private_app = app_state.clone();
        let subscription_gateway = self.config.subscriptions.clone().map(|config| {
            SubscriptionGateway::new(
                config,
                self.config
                    .authentication
                    .clone()
                    .expect("subscription configuration requires authentication"),
                internal_subscription
                    .clone()
                    .expect("subscription configuration has a private endpoint"),
                listener,
                self.lifecycle.metrics(),
                self.config.persisted_documents.clone(),
                self.config.refusal_outcome,
                DocumentLimits::new(&self.config.request_limits),
                Some(self.lifecycle.clone()),
                self.drain.clone(),
            )
        });
        let public_graphql_path = self.config.graphql_path.clone();
        let byte_routes = self.byte_routes.clone();
        let admin_runtime = self.config.admin.clone().map(|admin| {
            AdminRuntime::new(
                self.lifecycle.clone(),
                admin
                    .authentication
                    .clone()
                    .expect("validated administrative configuration has its own authentication"),
                self.config.scope_matcher.clone(),
                admin,
                self.config.schema_fetch_timeout,
                FetchLimits {
                    max_sdl_bytes: self.config.max_sdl_bytes,
                    max_descriptor_bytes: self.config.max_descriptor_bytes,
                    max_extension_payload_bytes: self.config.max_extension_payload_bytes,
                },
                u16::try_from(self.config.graceful_shutdown_timeout.as_secs())
                    .expect("validated graceful shutdown timeout fits u16"),
            )
        });
        let graceful_shutdown_timeout = hive_router::ntex::time::Seconds(
            u16::try_from(self.config.graceful_shutdown_timeout.as_secs())
                .expect("validated graceful shutdown timeout fits u16"),
        );
        let server = hive_router::ntex::server::build_with_config(async move || {
            Ok::<_, std::io::Error>(app_state.clone())
        })
        .affinity(AFFINITY)
        .load_balancing(LOAD_BALANCING)
        .graceful_shutdown_timeout(graceful_shutdown_timeout);
        #[cfg(target_family = "unix")]
        let server = server.disable_signals();
        let bound = owned_listener.map_or_else(|| drain::bind(listener), Ok);
        let bound = bound.and_then(|owned| {
            drain::listen(
                server,
                owned,
                listener_config("graphql-orm-router"),
                self.drain.clone(),
                async move |_: &RouterAppState| {
                    let paths = paths.clone();
                    let subscription_gateway = subscription_gateway.clone();
                    let public_graphql_path = public_graphql_path.clone();
                    let app = web::App::<RouterAppState>::new()
                        // The first registered middleware is the outermost one.
                        .middleware(DisconnectGuard)
                        // Ahead of the engine: byte routes never enter Hive's
                        // plugin chain, and unclaimed paths pass through.
                        .middleware(ByteRouteMiddleware(byte_routes.clone()))
                        .middleware(RequestIdentifiersService)
                        .middleware(PluginService::new(plugin_paths.clone(), None))
                        .middleware(deadlines.clone())
                        .configure(move |routes| {
                            if let Some(gateway) = subscription_gateway.clone() {
                                routes.service(
                                    web::resource(public_graphql_path.as_str())
                                        .guard(web::guard::fn_guard(|head| {
                                            head.headers()
                                                .get(hive_router::ntex::http::header::UPGRADE)
                                                // Non-text Upgrade values do not select the WebSocket route.
                                                .and_then(|value| value.to_str().ok())
                                                .is_some_and(|value| {
                                                    value.eq_ignore_ascii_case("websocket")
                                                })
                                        }))
                                        .route(web::get().to(move |request| {
                                            websocket_index(request, gateway.clone())
                                        })),
                                );
                            }
                            hive_router::configure_ntex_app(routes, &paths, None);
                        });
                    apply(OutermostLayer, app)
                },
            )
        });
        let server = bound.map_err(|error| {
            RouterError::new(
                RouterErrorKind::Server,
                format!("failed to bind public listener {listener}: {error}"),
            )
        });

        let admin_server = admin_runtime
            .map(|runtime| build_admin_server(runtime, self.drain.clone()))
            .transpose();
        let servers = match (server, admin_server) {
            (Ok(server), Ok(Some(admin))) => Ok(vec![server.run(), admin]),
            (Ok(server), Ok(None)) => Ok(vec![server.run()]),
            (_, Err(error)) => Err(error),
            (Err(error), _) => Err(error),
        };
        let result = match servers {
            Ok(servers) => {
                let _ = self.private_app.set(private_app);
                let controls = servers.clone();
                let serving = futures::future::try_join_all(servers);
                match futures::future::select(Box::pin(serving), Box::pin(shutdown)).await {
                    futures::future::Either::Left((result, _)) => result,
                    futures::future::Either::Right(((), serving)) => {
                        // WebSocket connections and private queries stop
                        // accepting work here; Ntex closes the listeners.
                        self.drain.stop();
                        futures::future::join_all(controls.iter().map(|server| server.stop(true)))
                            .await;
                        serving.await
                    }
                }
                .map(|_| ())
                .map_err(|error| {
                    RouterError::new(
                        RouterErrorKind::Server,
                        format!("router listener failed: {error}"),
                    )
                })
            }
            Err(error) => Err(error),
        };
        drop(self.private_app);
        background_tasks.shutdown();
        subgraph_error_logger.flush_drops();
        telemetry.graceful_shutdown().await;
        hive_router::invoke_shutdown_hooks(&shared_state).await;
        result
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct StaticGraphPluginConfig {
    runtime_id: u64,
}

struct StaticGraphPlugin {
    runtime: PluginRuntime,
}

#[derive(Clone)]
struct SelectedRouterPolicy(Option<Arc<crate::auth::AuthorizationCatalog>>);

// PluginContext read guards lock a DashMap shard. Keep only an owned snapshot:
// authority renewal writes the principal into this same context, and its key
// may share the policy's shard.
fn selected_policy(
    context: &hive_router::plugins::plugin_context::PluginContext,
) -> Option<SelectedRouterPolicy> {
    context
        .get_ref::<SelectedRouterPolicy>()
        .map(|selected| (*selected).clone())
}

/// The `Node` implementations of the graph this request is pinned to.
#[derive(Clone)]
struct SelectedNodeLookup(Option<Arc<crate::node_lookup::NodeLookup>>);

// As with the policy: clone the lookup out of the context so no shard read
// lock is held while the Node subgraph request executes.
fn selected_node_lookup(
    context: &hive_router::plugins::plugin_context::PluginContext,
) -> Option<SelectedNodeLookup> {
    context
        .get_ref::<SelectedNodeLookup>()
        .map(|selected| (*selected).clone())
}

/// How far operations can expand against the graph this request is pinned to.
#[derive(Clone)]
struct SelectedDocumentSchema(Arc<DocumentSchema>);

// As with the policy: hold no shard read lock while the document is checked.
fn selected_document_schema(
    context: &hive_router::plugins::plugin_context::PluginContext,
) -> Option<Arc<DocumentSchema>> {
    context
        .get_ref::<SelectedDocumentSchema>()
        .map(|selected| selected.0.clone())
}

/// The admitted subgraph execution targets of the graph this request is pinned to.
#[derive(Clone)]
struct SelectedExecutionTargets(Arc<crate::lifecycle::ExecutionTargets>);

// Clone the targets handle out of the context so no shard read lock is held
// while DNS/network policy validation awaits.
fn selected_execution_targets(
    context: &hive_router::plugins::plugin_context::PluginContext,
) -> Option<SelectedExecutionTargets> {
    context
        .get_ref::<SelectedExecutionTargets>()
        .map(|selected| (*selected).clone())
}

// Clone the connection continuity handle out of the context so no shard read
// lock is held while taking or binding the pending operation slot.
fn selected_connection_continuity(
    context: &hive_router::plugins::plugin_context::PluginContext,
) -> Option<Arc<InternalConnectionContinuity>> {
    context
        .get_ref::<Arc<InternalConnectionContinuity>>()
        .map(|slot| Arc::clone(&slot))
}

#[derive(Clone, Copy)]
pub(crate) struct TrustedInternalSubscription;

/// Set once an operation of this request reaches the execute stage or sends
/// a subgraph request. Hive raises every error it hands the error hook after
/// that point during or after execution, so none of them is a refusal. An
/// HTTP request has its own plugin context; a WebSocket connection shares one,
/// so WebSocket refusals are classified by the public gateway instead.
#[derive(Clone, Copy)]
struct ExecutionStarted;

/// Bearer of a private subscription connection whose scopes or signing keys
/// may change while the connection stays open. Kept in memory only, never
/// formatted.
struct RetainedConnectionBearer(String);

/// Verification key-set generation observed when a private subscription
/// connection authenticated.
#[derive(Clone, Copy)]
struct RetainedVerificationGeneration(u64);

/// A refusal names its code and, for a refused selection, only its response
/// path by response key. It never names the rule or the missing scope.
fn authorization_denial_error(denial: crate::auth::AuthorizationDenial) -> GraphQLError {
    let mut error = GraphQLError::from_message_and_code(denial.message, denial.code);
    if let Some(path) = denial.path {
        let mut segments =
            hive_router::executor::response::graphql_error::GraphQLErrorPath::with_capacity(
                path.len(),
            );
        for key in &path {
            segments.push_field(key);
        }
        error.path = Some(segments);
    }
    error
}

/// Why an operation's principal could not be confirmed.
fn authority_failure(
    error: &crate::AuthenticationError,
) -> (GraphQLError, hive_router::http::StatusCode) {
    if error.kind() == crate::AuthenticationErrorKind::InvalidCredential {
        (
            GraphQLError::from_message_and_code("invalid bearer credential", "UNAUTHENTICATED"),
            hive_router::http::StatusCode::UNAUTHORIZED,
        )
    } else {
        (
            GraphQLError::from_message_and_code(
                "authentication service unavailable",
                "UNAUTHENTICATED",
            ),
            hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
        )
    }
}

type InstallVerifiedRuntime = Arc<dyn Fn(&web::HttpRequest) + Send + Sync>;

#[derive(Clone)]
struct VerifiedRuntime {
    owner: std::sync::Weak<ActiveGraph>,
    // None poisons a runtime whose file changed during initialization. Hive may
    // have cached that failed verification; never select it again in this generation.
    install: Option<InstallVerifiedRuntime>,
}

/// Lock-free `ArcSwap` fast path keyed by active graph version, backed by a
/// serialized slow-path mutex so first-use manifest verification runs once per
/// graph version without contending on cache hits.
#[derive(Default)]
struct VerifiedRuntimeCache {
    fast: arc_swap::ArcSwap<BTreeMap<u64, VerifiedRuntime>>,
    slow: hive_router::tokio::sync::Mutex<BTreeMap<u64, VerifiedRuntime>>,
}

impl VerifiedRuntimeCache {
    fn get_fast(&self, version: u64) -> Option<Option<InstallVerifiedRuntime>> {
        self.fast
            .load()
            .get(&version)
            .map(|entry| entry.install.clone())
    }

    fn publish_locked(&self, entries: &BTreeMap<u64, VerifiedRuntime>) {
        self.fast.store(Arc::new(entries.clone()));
    }
}

// Hive acquires its own slot only after the HTTP hook, and skips it for
// plugin responses. Share admission here across every worker and graph
// generation, only for origins that have issued private capabilities.
struct SharedOrigins {
    timeout: std::time::Duration,
    slots: HashMap<url::Origin, Arc<Semaphore>>,
}

impl SharedOrigins {
    fn slots_for(&self, endpoint: &hive_router::http::Uri) -> Option<&Arc<Semaphore>> {
        let url = reqwest::Url::parse(&endpoint.to_string()).ok()?;
        self.slots.get(&url.origin())
    }
}

#[derive(Clone)]
struct PluginRuntime {
    private_queries: Option<Arc<SharedOrigins>>,
    lifecycle: Arc<GraphLifecycle>,
    authentication: Option<Arc<dyn AuthenticationProvider>>,
    admin_authentication: Option<Arc<dyn AuthenticationProvider>>,
    scope_matcher: Arc<dyn ScopeMatcher>,
    internal_subscription: Option<InternalSubscriptionEndpoint>,
    request_limits: crate::RequestLimits,
    introspection: bool,
    refusal_outcome: bool,
    subgraph_error_masking: SubgraphErrorMasker,
    subgraph_error_logger: Arc<SubgraphErrorLogger>,
    strict_persisted_documents: bool,
    persisted_documents_enabled: bool,
    persisted_documents: Option<crate::persisted::PersistedDocuments>,
    verified_runtimes: Arc<VerifiedRuntimeCache>,
    /// Hive's schema state, set once the engine is configured and before the
    /// listener opens. Weak, because the engine owns the plugin holding this.
    engine_schema: Arc<OnceLock<std::sync::Weak<hive_router::SchemaState>>>,
    cache_memory: Arc<CacheMemory>,
    websocket_early_refusal_bytes: usize,
}

struct PendingPluginRuntime(u64);

impl PendingPluginRuntime {
    fn register(id: u64, runtime: PluginRuntime) -> Self {
        plugin_runtimes()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, runtime);
        Self(id)
    }
}

impl Drop for PendingPluginRuntime {
    fn drop(&mut self) {
        remove_plugin_runtime(self.0);
    }
}

fn plugin_runtimes() -> &'static Mutex<BTreeMap<u64, PluginRuntime>> {
    PLUGIN_RUNTIMES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn remove_plugin_runtime(runtime_id: u64) -> Option<PluginRuntime> {
    plugin_runtimes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&runtime_id)
}

impl StaticGraphPlugin {
    async fn pin_verified_runtime(
        &self,
        request: &web::HttpRequest,
        selected: &Arc<crate::lifecycle::ActiveRouterGraph>,
    ) -> Result<(), ()> {
        let Some(documents) = &self.runtime.persisted_documents else {
            return Ok(());
        };
        let version = selected.graph.version;
        if let Some(cached) = self.runtime.verified_runtimes.get_fast(version) {
            let install = cached.ok_or(())?;
            install(request);
            return Ok(());
        }
        // Serialize first-use verification so a concurrent request cannot reuse
        // an engine-cached runtime before its manifest has been checked.
        let mut entries = self.runtime.verified_runtimes.slow.lock().await;
        entries.retain(|_, entry| entry.owner.strong_count() != 0);
        if let Some(cached) = entries.get(&version).map(|entry| entry.install.clone()) {
            self.runtime.verified_runtimes.publish_locked(&entries);
            let install = cached.ok_or(())?;
            install(request);
            return Ok(());
        }
        documents.verify_snapshot_async().await.map_err(|_| ())?;
        let schema = self
            .runtime
            .engine_schema
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(())?;
        let runtime = schema.select_supergraph(request).await;
        let verified = documents.verify_snapshot_async().await.is_ok();
        if !verified {
            entries.insert(
                version,
                VerifiedRuntime {
                    owner: Arc::downgrade(&selected.graph),
                    install: None,
                },
            );
            self.runtime.verified_runtimes.publish_locked(&entries);
            return Err(());
        }
        let runtime = runtime.map_err(|_| ())?.ok_or(())?;
        let install: InstallVerifiedRuntime = Arc::new(move |request| {
            hive_router::telemetry::logging::summary::record(|summary| {
                summary.set_supergraph_name(&runtime.snapshot.name);
            });
            request.extensions_mut().insert(runtime.clone());
        });
        install(request);
        entries.insert(
            version,
            VerifiedRuntime {
                owner: Arc::downgrade(&selected.graph),
                install: Some(install),
            },
        );
        self.runtime.verified_runtimes.publish_locked(&entries);
        Ok(())
    }
}

impl StaticGraphPlugin {
    /// Returns this operation's principal. Hive shares one plugin context
    /// across the operations of a private subscription connection; once the
    /// connection's expanded scopes pass their authority deadline, or the
    /// provider reports a newer authority generation, its retained bearer is
    /// authenticated again. The result replaces the old principal, so a
    /// refreshed catalogue's removals apply at once and a stale one refuses
    /// the operation.
    fn operation_principal(
        &self,
        context: &hive_router::plugins::plugin_context::PluginContext,
    ) -> Result<Option<AuthenticatedPrincipal>, crate::AuthenticationError> {
        let principal = context
            .get_ref::<AuthenticatedPrincipal>()
            .map(|principal| (*principal).clone());
        let Some(principal) = principal else {
            return Ok(None);
        };
        let Some(provider) = &self.runtime.authentication else {
            return Ok(Some(principal));
        };
        let verification_generation = context
            .get_ref::<RetainedVerificationGeneration>()
            .map(|generation| generation.0);
        let verification_changed = verification_generation.is_some()
            && provider.verification_generation() != verification_generation;
        let generation_changed = principal.authority_generation().is_some()
            && provider.authority_generation() != principal.authority_generation();
        let deadline_elapsed = principal
            .authority_valid_until()
            .is_some_and(|deadline| provider.monotonic_now() >= deadline);
        if !verification_changed && !generation_changed && !deadline_elapsed {
            return Ok(Some(principal));
        }
        // Ordinary HTTP requests authenticate per request and retain nothing.
        let bearer = context
            .get_ref::<RetainedConnectionBearer>()
            .map(|bearer| bearer.0.clone());
        let Some(bearer) = bearer else {
            return Ok(Some(principal));
        };
        let (refreshed, verified_generation) =
            provider.authenticate_bearer_with_generation(&bearer)?;
        context.insert(refreshed.clone());
        // Without a reported generation the previous one stays retained, so
        // later key rotations are still noticed.
        if let Some(generation) = verified_generation {
            context.insert(RetainedVerificationGeneration(generation));
        }
        Ok(Some(refreshed))
    }
}

#[hive_router::async_trait]
impl RouterPlugin for StaticGraphPlugin {
    type Config = StaticGraphPluginConfig;

    fn plugin_name() -> &'static str {
        STATIC_GRAPH_PLUGIN
    }

    fn on_plugin_init(mut payload: OnPluginInitPayload<Self>) -> OnPluginInitResult<Self> {
        let config = payload.config()?;
        let Some(runtime) = remove_plugin_runtime(config.runtime_id) else {
            return OnPluginInitPayload::<Self>::error(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "prepared router runtime is unavailable",
            ));
        };
        let active = runtime.lifecycle.load();
        if let Some(authorization) = &active.authorization
            && let Err(error) = authorization.ensure_bound_to(&active.graph)
        {
            return OnPluginInitPayload::<Self>::error(error);
        }
        for (id, provider) in [
            (
                "graphql-orm-router-authentication-refresh",
                &runtime.authentication,
            ),
            (
                "graphql-orm-router-admin-authentication-refresh",
                &runtime.admin_authentication,
            ),
        ] {
            if let Some(provider) = provider
                && let Some(interval) = provider.refresh_interval()
            {
                payload.register_background_task(AuthenticationRefreshTask {
                    id,
                    provider: provider.clone(),
                    metrics: runtime.lifecycle.metrics(),
                    interval,
                });
            }
        }
        payload.register_background_task(SchemaRefreshTask {
            lifecycle: runtime.lifecycle.clone(),
            interval: runtime.lifecycle.poll_interval(),
        });
        payload.initialize_plugin(Self { runtime })
    }

    fn on_http_request<'request>(
        &'request self,
        payload: OnHttpRequestHookPayload<'request>,
    ) -> OnHttpRequestHookFuture<'request> {
        Box::pin(async move {
            self.runtime.lifecycle.metrics().graphql_request();
            // Only the in-process client can supply this Rust type. No HTTP
            // header, GraphQL extension or connection state selects this path.
            if self.runtime.private_queries.is_some() {
                if Invocation::private_media_type(payload.router_http_request.headers()) {
                    return payload.end_with_graphql_error(
                        Invocation::failure(),
                        hive_router::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    );
                }
                if let Some(invocation) = payload
                    .router_http_request
                    .extensions()
                    .get::<Arc<Invocation>>()
                    .cloned()
                {
                    payload.context.insert(invocation);
                }
            }
            let selected = self.runtime.lifecycle.load();
            payload.set_supergraph(selected.graph.hive.clone());
            payload
                .context
                .insert(SelectedRouterPolicy(selected.authorization.clone()));
            payload
                .context
                .insert(SelectedNodeLookup(selected.graph.node_lookup.clone()));
            payload
                .context
                .insert(SelectedExecutionTargets(selected.execution_targets.clone()));
            payload.context.insert(SelectedDocumentSchema(
                selected.graph.document_schema.clone(),
            ));
            if let Some(internal) = &self.runtime.internal_subscription {
                let is_internal_subscription = payload.router_http_request.path() == internal.path;
                let mut internal_headers = payload
                    .router_http_request
                    .headers()
                    .get_all(INTERNAL_SUBSCRIPTION_HEADER);
                let first_internal = internal_headers.next();
                if is_internal_subscription && internal_headers.next().is_some() {
                    return invalid_bearer_response(payload, self.runtime.refusal_outcome);
                }
                let supplied = first_internal
                    // Non-text credentials are refused by the authorization check.
                    .and_then(credential_text);
                if !internal.authorizes(payload.router_http_request.path(), supplied) {
                    return invalid_bearer_response(payload, self.runtime.refusal_outcome);
                }
                if is_internal_subscription {
                    let mut connection_headers = payload
                        .router_http_request
                        .headers()
                        .get_all(INTERNAL_SUBSCRIPTION_CONNECTION_HEADER);
                    let first_connection = connection_headers.next();
                    if connection_headers.next().is_some() {
                        return invalid_bearer_response(payload, self.runtime.refusal_outcome);
                    }
                    let Some(slot) = first_connection
                        .and_then(credential_text)
                        .and_then(|token| internal.take_connection(token))
                    else {
                        return invalid_bearer_response(payload, self.runtime.refusal_outcome);
                    };
                    payload.context.insert(TrustedInternalSubscription);
                    payload.context.insert(slot);
                }
            }
            // Reject duplicate Authorization headers before authentication or
            // downstream propagation on every GraphQL request.
            let mut supplied_authorizations = payload
                .router_http_request
                .headers()
                .get_all(hive_router::http::header::AUTHORIZATION);
            let first_authorization = supplied_authorizations.next();
            if supplied_authorizations.next().is_some() {
                return invalid_bearer_response(payload, self.runtime.refusal_outcome);
            }
            let first_authorization = first_authorization.cloned();
            let payload = if self.runtime.persisted_documents_enabled {
                let (request, body, state) = payload.router_http_request.into_parts();
                let verified = self.pin_verified_runtime(&request, &selected).await.is_ok();
                // Runtime selection borrows this request; it never retains a clone.
                // Restore the original body before the normal authentication and
                // GraphQL pipeline continue.
                let router_http_request = web::WebRequest::from_parts(request, body, state);
                let payload = OnHttpRequestHookPayload {
                    router_http_request,
                    context: payload.context,
                    request_context: payload.request_context,
                };
                if !verified {
                    return payload.end_with_graphql_error(
                        self.refusal(GraphQLError::from_message_and_code(
                            "Persisted document runtime is unavailable",
                            "SERVICE_UNAVAILABLE",
                        )),
                        hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                    );
                }
                payload
            } else {
                payload
            };
            let Some(provider) = &self.runtime.authentication else {
                return payload.proceed();
            };
            let Some(authorization) = first_authorization else {
                return payload.proceed();
            };
            let Some(authorization) = credential_text(&authorization) else {
                return invalid_bearer_response(payload, self.runtime.refusal_outcome);
            };
            let Some(token) = strict_bearer_token(authorization) else {
                return invalid_bearer_response(payload, self.runtime.refusal_outcome);
            };
            // A private subscription connection keeps this principal for every
            // later operation, so it retains the generation whose keys verified
            // this bearer: a key-set refresh racing the handshake cannot skip
            // later checks. Ordinary requests retain nothing.
            let internal = payload
                .context
                .get_ref::<TrustedInternalSubscription>()
                .is_some();
            let verified = if internal {
                provider.authenticate_bearer_with_generation(token)
            } else {
                provider
                    .authenticate_bearer(token)
                    .map(|principal| (principal, None))
            };
            match verified {
                Ok((principal, verification_generation)) => {
                    // Retain the bearer when its scopes or verification keys can
                    // change while the socket stays open.
                    let needs_recheck = principal.authority_valid_until().is_some()
                        || principal.authority_generation().is_some()
                        || verification_generation.is_some();
                    if internal && needs_recheck {
                        payload
                            .context
                            .insert(RetainedConnectionBearer(token.to_owned()));
                        if let Some(generation) = verification_generation {
                            payload
                                .context
                                .insert(RetainedVerificationGeneration(generation));
                        }
                    }
                    payload.context.insert(principal);
                    payload.proceed()
                }
                Err(error) => {
                    let unavailable =
                        matches!(error.kind(), crate::AuthenticationErrorKind::Unavailable);
                    payload.end_with_graphql_error(
                        self.refusal(GraphQLError::from_message_and_code(
                            if unavailable {
                                "authentication service unavailable"
                            } else {
                                "invalid bearer credential"
                            },
                            "UNAUTHENTICATED",
                        )),
                        if unavailable {
                            hive_router::http::StatusCode::SERVICE_UNAVAILABLE
                        } else {
                            hive_router::http::StatusCode::UNAUTHORIZED
                        },
                    )
                }
            }
        })
    }

    async fn on_graphql_params<'execution>(
        &'execution self,
        payload: hive_router::plugins::hooks::on_graphql_params::OnGraphQLParamsStartHookPayload<
            'execution,
        >,
    ) -> hive_router::plugins::hooks::on_graphql_params::OnGraphQLParamsStartHookResult<'execution>
    {
        if payload
            .context
            .get_ref::<TrustedInternalSubscription>()
            .is_some()
        {
            let Some(internal) = &self.runtime.internal_subscription else {
                return payload.end_with_graphql_error(
                    self.refusal(GraphQLError::from_message_and_code(
                        "Subscription continuity binding is unavailable",
                        "SUBSCRIPTION_CONTINUITY_LOST",
                    )),
                    hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                );
            };
            let Some(slot) = selected_connection_continuity(payload.context) else {
                return payload.end_with_graphql_error(
                    self.refusal(GraphQLError::from_message_and_code(
                        "Subscription continuity binding is unavailable",
                        "SUBSCRIPTION_CONTINUITY_LOST",
                    )),
                    hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                );
            };
            let Some(binding) = slot.take() else {
                return payload.end_with_graphql_error(
                    self.refusal(GraphQLError::from_message_and_code(
                        "Subscription continuity binding is missing",
                        "SUBSCRIPTION_CONTINUITY_LOST",
                    )),
                    hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                );
            };
            let identifiers = hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
                .try_with(Arc::clone)
                .ok();
            let life = identifiers.as_ref().map(Arc::downgrade);
            if let Some(op_id) = binding.operation_id {
                let Some(identifiers) = &identifiers else {
                    binding.bind(life).await;
                    return payload.end_with_graphql_error(
                        self.refusal(GraphQLError::from_message_and_code(
                            "Subscription continuity binding is unavailable",
                            "SUBSCRIPTION_CONTINUITY_LOST",
                        )),
                        hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                    );
                };
                internal.continuity.bind_request(identifiers, op_id);
            }
            binding.bind(life).await;
            return payload.proceed();
        }
        // The pinned runtime accepts one operation object, never an HTTP batch.
        // Refuse arrays before decoding, with a stable persistence error and
        // without exposing the decoder's input excerpt in the response.
        if self.runtime.strict_persisted_documents
            && payload.body.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'[')
        {
            return payload.end_with_graphql_error(
                self.refusal(GraphQLError::from_message_and_code(
                    "Persisted document extraction failed",
                    "PERSISTED_DOCUMENT_EXTRACTION_FAILED",
                )),
                hive_router::http::StatusCode::BAD_REQUEST,
            );
        }
        // Apply the router's own nesting limit before Hive decodes the request.
        // Hive reads GraphQL parameters from the query string only for GET.
        let within_limit =
            if *payload.router_http_request.method == hive_router::http::Method::GET {
                payload.router_http_request.uri.query().is_none_or(|query| {
                    crate::nesting::query_parameters_within_limit(query.as_str())
                })
            } else {
                crate::nesting::json_within_limit(&payload.body)
            };
        if !within_limit {
            return payload.end_with_graphql_error(
                self.refusal(GraphQLError::from_message_and_code(
                    "GraphQL request JSON exceeds the nesting limit",
                    "BAD_REQUEST",
                )),
                hive_router::http::StatusCode::BAD_REQUEST,
            );
        }
        payload.proceed()
    }

    // Hive also negotiates `text/event-stream` and `multipart/mixed`
    // subscription streams on the public HTTP path, including GET. Those
    // streams bypass the public WebSocket gateway's mandatory bearer, expiry
    // teardown, attempt limiter, and continuity signalling, and Hive does not
    // run the execute hook for subscriptions. Refuse every subscription that
    // did not arrive through the authenticated private gateway endpoint,
    // before validation, planning, or any upstream work. The parsed document
    // is Hive's own, and the check covers every operation the request could
    // select, so it is never narrower than Hive's operation selection.
    async fn on_graphql_parse<'execution>(
        &'execution self,
        payload: OnGraphQLParseStartHookPayload<'execution>,
    ) -> OnGraphQLParseHookResult<'execution> {
        record_client_operation_name(payload.graphql_params.operation_name.as_deref());
        let trusted_internal = payload
            .context
            .get_ref::<TrustedInternalSubscription>()
            .is_some();
        let operation_name = payload.graphql_params.operation_name.clone();
        let private =
            self.runtime.private_queries.is_some() && payload.context.contains::<Arc<Invocation>>();
        let gateway_enabled = self.runtime.internal_subscription.is_some();
        let metrics = self.runtime.lifecycle.metrics();
        let refusal_outcome = self.runtime.refusal_outcome;
        let limits = DocumentLimits::new(&self.runtime.request_limits);
        let schema = selected_document_schema(payload.context);
        // Hive refuses introspection itself unless it is enabled. When it is
        // enabled on an authenticated router it still needs a validated
        // caller, as every described root field does.
        let introspection_needs_caller = self.runtime.introspection
            && self.runtime.authentication.is_some()
            && payload
                .context
                .get_ref::<AuthenticatedPrincipal>()
                .is_none();
        let cache_memory = self.runtime.cache_memory.clone();
        let query = &payload.graphql_params.query;
        payload.on_end(move |payload| {
            if matches!(payload.cache_hint, CacheHint::Miss) {
                cache_memory.document_parsed(query, &payload.document);
            }
            // Bound the document before validation and planning. The WebSocket
            // gateway has done so already, but the graph can have changed.
            let (document, name) = (&payload.document, operation_name.as_deref());
            let within_limits = match schema.as_deref() {
                Some(schema) => limits.check_once(document, name, schema),
                None => limits.check(document, name, None),
            };
            if let Err(refused) = within_limits {
                metrics.graphql_error();
                return payload.end_with_graphql_error(
                    crate::outcome::refusal(
                        GraphQLError::from_message_and_code(refused.message(), refused.code()),
                        refusal_outcome,
                    ),
                    hive_router::http::StatusCode::BAD_REQUEST,
                );
            }
            if private {
                use hive_router::graphql_tools::static_graphql::query::OperationDefinition;
                let mut operations = selectable_operations(document, None);
                if !matches!(operations.next(), Some(OperationDefinition::Query(q)) if q.name.as_deref() == name)
                    || operations.next().is_some() || may_select_introspection(document, name)
                {
                    drop(operations);
                    return payload.end_with_graphql_error(Invocation::failure(), hive_router::http::StatusCode::BAD_REQUEST);
                }
            }
            if trusted_internal {
                return payload.proceed();
            }
            if may_select_subscription(&payload.document, operation_name.as_deref()) {
                metrics.graphql_error();
                return payload.end_with_graphql_error(
                    crate::outcome::refusal(
                        http_subscription_refusal(gateway_enabled),
                        refusal_outcome,
                    ),
                    hive_router::http::StatusCode::BAD_REQUEST,
                );
            }
            if introspection_needs_caller
                && may_select_introspection(&payload.document, operation_name.as_deref())
            {
                metrics.graphql_error();
                return payload.end_with_graphql_error(
                    crate::outcome::refusal(
                        GraphQLError::from_message_and_code(
                            "authentication is required",
                            "UNAUTHENTICATED",
                        ),
                        refusal_outcome,
                    ),
                    hive_router::http::StatusCode::UNAUTHORIZED,
                );
            }
            payload.proceed()
        })
    }

    // Bound how many errors one document reports.
    async fn on_graphql_validation<'execution>(
        &'execution self,
        payload: OnGraphQLValidationStartHookPayload<'execution>,
    ) -> OnGraphQLValidationStartHookResult<'execution> {
        payload.with_validation_rule(ErrorLimit).proceed()
    }

    async fn on_query_plan<'execution>(
        &'execution self,
        payload: OnQueryPlanStartHookPayload<'execution>,
    ) -> OnQueryPlanStartHookResult<'execution> {
        // Not earlier: this needs the planner, and only an authorized operation gets here.
        if let Some(refused) = refusal_before_planning(
            payload.planner.supergraph(),
            payload.filtered_operation_for_plan,
        ) {
            return payload.end_with_response(
                PlanExecutionOutput::from_graphql_errors_to_response(
                    vec![self.refusal(GraphQLError::from_message_and_code(
                        refused.message(),
                        refused.code(),
                    ))],
                    hive_router::http::StatusCode::BAD_REQUEST,
                ),
            );
        }
        if self.runtime.private_queries.is_some()
            && let Some(call) = Invocation::selected(payload.context)
        {
            call.pin_schema(payload.planner.supergraph());
        }
        payload.on_end(|payload| {
            if matches!(payload.cache_hint, CacheHint::Miss) {
                self.runtime.cache_memory.operation_planned();
            }
            payload.proceed()
        })
    }

    async fn on_graphql_analysis<'execution>(
        &'execution self,
        payload: &mut OnGraphqlAnalysisHookPayload<'execution>,
    ) -> OnGraphqlAnalysisHookResult {
        self.runtime.cache_memory.operation_normalized();
        crate::deadlines::identify(payload.context, &payload.client_request_details.operation);
        // Backstop for the parse-stage refusal: Hive's selected operation is
        // authoritative here, and this still precedes planning and execution.
        if payload.client_request_details.operation.kind == "subscription" {
            if payload
                .context
                .get_ref::<TrustedInternalSubscription>()
                .is_none()
            {
                self.runtime.lifecycle.metrics().graphql_error();
                return OnGraphqlAnalysisHookResult::EndWithResponse(
                    PlanExecutionOutput::from_graphql_errors_to_response(
                        vec![self.refusal(http_subscription_refusal(
                            self.runtime.internal_subscription.is_some(),
                        ))],
                        hive_router::http::StatusCode::BAD_REQUEST,
                    ),
                );
            }
            let bound = self
                .runtime
                .internal_subscription
                .as_ref()
                .is_some_and(|internal| {
                    hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
                        .try_with(|identifiers| internal.continuity.is_request_bound(identifiers))
                        .unwrap_or(false)
                });
            if !bound {
                self.runtime.lifecycle.metrics().graphql_error();
                return OnGraphqlAnalysisHookResult::EndWithResponse(
                    PlanExecutionOutput::from_graphql_errors_to_response(
                        vec![self.refusal(GraphQLError::from_message_and_code(
                            "Subscription continuity binding is required",
                            "SUBSCRIPTION_CONTINUITY_LOST",
                        ))],
                        hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                    ),
                );
            }
        }
        if payload.filtered_operation_for_plan.selection_set.cost()
            > self.runtime.request_limits.max_fields as u64
        {
            return OnGraphqlAnalysisHookResult::EndWithResponse(
                PlanExecutionOutput::from_graphql_errors_to_response(
                    vec![self.refusal(GraphQLError::from_message_and_code(
                        DocumentRefusal::Fields.message(),
                        DocumentRefusal::Fields.code(),
                    ))],
                    hive_router::http::StatusCode::BAD_REQUEST,
                ),
            );
        }
        let selected = selected_policy(payload.context);
        let Some(catalog) = selected.as_ref().and_then(|selected| selected.0.as_ref()) else {
            if self.runtime.authentication.is_some() {
                return OnGraphqlAnalysisHookResult::EndWithResponse(
                    PlanExecutionOutput::from_graphql_errors_to_response(
                        vec![self.refusal(GraphQLError::from_message_and_code(
                            "authorization state is unavailable",
                            "UNAUTHENTICATED",
                        ))],
                        hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                    ),
                );
            }
            return OnGraphqlAnalysisHookResult::Proceed;
        };
        let Some(principal) = contain_now("operation authentication", || {
            self.operation_principal(payload.context)
        }) else {
            let (error, status) = internal_failure();
            return OnGraphqlAnalysisHookResult::EndWithResponse(
                PlanExecutionOutput::from_graphql_errors_to_response(vec![error], status),
            );
        };
        let principal = match principal {
            Ok(principal) => principal,
            Err(error) => {
                let (graphql_error, status) = authority_failure(&error);
                return OnGraphqlAnalysisHookResult::EndWithResponse(
                    PlanExecutionOutput::from_graphql_errors_to_response(
                        vec![self.refusal(graphql_error)],
                        status,
                    ),
                );
            }
        };
        // Hive has already moved supplied values into its coerced-variable
        // payload at this hook. The public WebSocket gateway therefore copies
        // a bounded projection of authorization-capable scalar values into a
        // reserved extension before it enters Hive. Only the authenticated
        // private endpoint may activate that extension; ordinary HTTP clients
        // cannot spoof it. Values omitted by the bound fail closed under
        // complete variable resolution.
        let trusted_subscription = payload
            .context
            .get_ref::<TrustedInternalSubscription>()
            .is_some();
        let subscription_variables = trusted_subscription.then(|| {
            payload
                .graphql_params
                .extensions
                .as_ref()
                .and_then(|extensions| extensions.get(INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION))
                .and_then(|variables| variables.as_object())
                .map(|variables| {
                    variables
                        .iter()
                        .map(|(name, value)| (name.to_owned(), value.clone()))
                        .collect::<std::collections::HashMap<_, _>>()
                })
                .unwrap_or_default()
        });
        let variables = subscription_variables
            .as_ref()
            .unwrap_or(&payload.graphql_params.variables);
        let Some(denials) = contain_now("operation authorization", || {
            catalog.authorize_operation(
                payload.filtered_operation_for_plan,
                variables,
                principal.as_ref(),
                self.runtime.scope_matcher.as_ref(),
                if trusted_subscription {
                    VariableResolution::Complete
                } else {
                    VariableResolution::Preflight
                },
            )
        }) else {
            let (error, status) = internal_failure();
            return OnGraphqlAnalysisHookResult::EndWithResponse(
                PlanExecutionOutput::from_graphql_errors_to_response(vec![error], status),
            );
        };
        if denials.is_empty() {
            return OnGraphqlAnalysisHookResult::Proceed;
        }
        self.runtime
            .lifecycle
            .metrics()
            .authorization_denied(denials.len());
        let errors = denials
            .into_iter()
            .map(|denial| self.refusal(authorization_denial_error(denial)))
            .collect::<Vec<_>>();
        OnGraphqlAnalysisHookResult::EndWithResponse(
            PlanExecutionOutput::from_graphql_errors_to_response(
                errors,
                hive_router::http::StatusCode::OK,
            ),
        )
    }

    async fn on_execute<'execution>(
        &'execution self,
        payload: OnExecuteStartHookPayload<'execution>,
    ) -> OnExecuteStartHookResult<'execution> {
        // Every refusal below still precedes any subgraph request. Errors Hive
        // reports to the error hook from here on come from execution.
        payload.context.insert(ExecutionStarted);
        let trusted_internal = payload
            .context
            .get_ref::<TrustedInternalSubscription>()
            .is_some();
        let metrics = self.runtime.lifecycle.metrics();
        let early_refusal_bytes = self.runtime.websocket_early_refusal_bytes;
        let proceed = move |payload: OnExecuteStartHookPayload<'execution>| {
            if !trusted_internal {
                crate::deadlines::activate(payload.context, payload.query_plan);
                return payload.proceed();
            }
            payload.on_end(move |end_payload| {
                // Approximate pre-projection early refusal for huge one-shot
                // WebSocket responses (sits above the configured
                // `subscriptions.maxResultBytes` bound so valid responses
                // carrying unprojected federation keys or `@requires` fields
                // are not refused early). The gateway enforces the exact
                // configured bound on every projected result.
                if !graphql_response_within_bytes(
                    &end_payload.data,
                    &end_payload.errors,
                    &end_payload.extensions,
                    early_refusal_bytes,
                ) {
                    metrics.graphql_error();
                    return end_payload.end_with_graphql_error(
                        GraphQLError::from_message_and_code(
                            "GraphQL WebSocket response exceeds the maximum frame size",
                            "RESPONSE_TOO_LARGE",
                        ),
                        hive_router::http::StatusCode::OK,
                    );
                }
                end_payload.proceed()
            })
        };
        let selected = selected_policy(payload.context);
        let Some(catalog) = selected.as_ref().and_then(|selected| selected.0.as_ref()) else {
            if self.runtime.authentication.is_some() {
                return payload.end_with_graphql_error(
                    self.refusal(GraphQLError::from_message_and_code(
                        "authorization state is unavailable",
                        "UNAUTHENTICATED",
                    )),
                    hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
                );
            }
            return proceed(payload);
        };
        let Some(principal) = contain_now("operation authentication", || {
            self.operation_principal(payload.context)
        }) else {
            let (error, status) = internal_failure();
            return payload.end_with_graphql_error(error, status);
        };
        let principal = match principal {
            Ok(principal) => principal,
            Err(error) => {
                let (graphql_error, status) = authority_failure(&error);
                return payload.end_with_graphql_error(self.refusal(graphql_error), status);
            }
        };
        // WebSocket plugin context is connection-scoped, so never cache an
        // operation's variables there. The execute hook owns the exact coerced
        // values for this HTTP or WebSocket operation and still runs before any
        // subgraph execution.
        let empty_variables = std::collections::HashMap::new();
        let variables = payload.variable_values.as_ref().unwrap_or(&empty_variables);
        let Some(denials) = contain_now("operation authorization", || {
            catalog.authorize_operation(
                payload.operation_for_plan,
                variables,
                principal.as_ref(),
                self.runtime.scope_matcher.as_ref(),
                VariableResolution::Complete,
            )
        }) else {
            let (error, status) = internal_failure();
            return payload.end_with_graphql_error(error, status);
        };
        if denials.is_empty() {
            if self.runtime.private_queries.is_some()
                && let Some(call) = Invocation::selected(payload.context)
                && !(selected_execution_targets(payload.context)
                    .is_some_and(|targets| targets.0.is_static(call.subgraph()))
                    && call.permits(&payload, principal.as_ref()))
            {
                return payload.end_with_graphql_error(
                    Invocation::failure(),
                    hive_router::http::StatusCode::BAD_REQUEST,
                );
            }
            return proceed(payload);
        }
        self.runtime
            .lifecycle
            .metrics()
            .authorization_denied(denials.len());
        payload.end_with_graphql_errors(
            denials
                .into_iter()
                .map(|denial| self.refusal(authorization_denial_error(denial))),
            hive_router::http::StatusCode::OK,
        )
    }

    async fn on_subgraph_execute<'execution>(
        &'execution self,
        mut payload: OnSubgraphExecuteStartHookPayload<'execution>,
    ) -> OnSubgraphExecuteStartHookResult<'execution> {
        let subgraph = payload.subgraph_name;
        if subgraph == crate::node_lookup::NODE_SUBGRAPH_NAME {
            return payload.proceed();
        }
        // Hive has resolved the effective HTTP endpoint here. Private calls
        // acquire in the HTTP hook instead, where their exchange replaces Hive's.
        if let Some(origins) = &self.runtime.private_queries
            && let Some(slots) = origins.slots_for(payload.executor.endpoint())
            && Invocation::selected(payload.context).is_none()
        {
            payload.executor = SharedExecutor::wrap(
                payload.executor,
                slots.clone(),
                origins.timeout,
                self.runtime.lifecycle.metrics(),
            );
        }
        // The scoped timer must include admission and supply the shared
        // executor with the approved budget before it starts waiting.
        crate::deadlines::apply_fetch(&mut payload);
        payload.on_end(move |mut payload| {
            if let Some(errors) = &mut payload.execution_result.errors {
                for error in errors {
                    self.runtime.subgraph_error_logger.log(subgraph, error);
                    self.runtime.subgraph_error_masking.prepare(error);
                }
            }
            payload.proceed()
        })
    }

    async fn on_subgraph_http_request<'execution>(
        &'execution self,
        payload: OnSubgraphHttpRequestHookPayload<'execution>,
    ) -> OnSubgraphHttpRequestHookResult<'execution> {
        payload.context.insert(ExecutionStarted);
        if payload.subgraph_name == crate::node_lookup::NODE_SUBGRAPH_NAME {
            // The router-hosted Node subgraph is never contacted over the
            // network; answer from the graph this request is pinned to.
            let selected = selected_node_lookup(payload.context);
            let response = crate::node_lookup::execute(
                selected.as_ref().and_then(|selected| selected.0.as_ref()),
                &payload.body,
            );
            let mut headers = hive_router::http::HeaderMap::new();
            headers.insert(
                hive_router::http::header::CONTENT_TYPE,
                hive_router::http::HeaderValue::from_static("application/json"),
            );
            return payload.end_with_response(hive_router::SubgraphHttpResponse {
                status: hive_router::http::StatusCode::OK,
                headers: Arc::new(headers),
                body: serde_json::to_vec(&response)
                    .expect("a JSON value always serializes")
                    .into(),
            });
        }
        let metrics = self.runtime.lifecycle.metrics();
        let started = SharedExecutor::admission_started().unwrap_or_else(|| {
            metrics.subgraph_request();
            Instant::now()
        });
        let target_valid = match selected_execution_targets(payload.context) {
            Some(targets) => targets
                .0
                .validate(payload.subgraph_name, &payload.endpoint.to_string())
                .await
                .is_ok(),
            None => false,
        };
        if !target_valid {
            return payload.end_with_graphql_error(
                GraphQLError::from_message_and_code(
                    "dynamic subgraph destination failed network policy",
                    "SUBGRAPH_UNAVAILABLE",
                ),
                hive_router::http::StatusCode::SERVICE_UNAVAILABLE,
            );
        }
        if let Some(origins) = &self.runtime.private_queries
            && let Some(call) = Invocation::selected(payload.context)
        {
            // Queueing and reading the entire private reply share one deadline.
            let result = call
                .exchange(
                    &payload,
                    origins.slots_for(payload.endpoint).map(Arc::as_ref),
                    (started + origins.timeout).into(),
                )
                .await;
            metrics.subgraph_response(
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                result.is_ok(),
            );
            return payload.end_with_response(Invocation::subgraph_response(result));
        }
        payload.on_end(move |payload| {
            metrics.subgraph_response(
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                payload.response.status.is_success(),
            );
            payload.proceed()
        })
    }

    fn on_graphql_error<'request>(
        &'request self,
        mut payload: OnGraphQLErrorHookPayload<'request>,
    ) -> OnGraphQLErrorHookResult<'request> {
        self.runtime.lifecycle.metrics().graphql_error();
        if self
            .runtime
            .subgraph_error_masking
            .finish(&mut payload.error)
        {
            return payload.proceed();
        }
        if self.runtime.persisted_documents_enabled
            && matches!(
                payload.error.extensions.code.as_deref(),
                Some(
                    "PERSISTED_DOCUMENT_NOT_FOUND"
                        | "PERSISTED_DOCUMENT_ID_REQUIRED"
                        | "PERSISTED_DOCUMENT_EXTRACTION_FAILED"
                )
            )
        {
            payload.error.message = "Persisted document request refused".to_owned();
        }
        // The router's own refusals end their hooks with a response and never
        // reach this hook. An HTTP error that arrives here before the execute
        // stage is one of Hive's own pipeline errors (request, parse,
        // validation, limits, persisted document, variable coercion,
        // planning), raised before any subgraph request. This relies on Hive's
        // inbound request deduplication staying disabled (see
        // `build_hive_config`), so no request can receive another request's
        // execution error.
        //
        // Hive's subscription branch runs neither the execute hook nor the
        // subgraph request hook, so `ExecutionStarted` is never set for a
        // subscription and its absence proves nothing there. The only
        // subscriptions Hive serves arrive on the private gateway endpoint
        // (`TrustedInternalSubscription`); they are never marked here. Their
        // `error` frames are classified by code instead, in
        // `outcome::mark_hive_websocket_refusal`, whose unit test pins that
        // execution codes stay unmarked.
        if self.runtime.refusal_outcome
            && payload.context.get_ref::<ExecutionStarted>().is_none()
            && payload
                .context
                .get_ref::<TrustedInternalSubscription>()
                .is_none()
            && payload.error.extensions.code.as_deref() != Some(crate::outcome::GATEWAY_TIMEOUT)
        {
            crate::outcome::mark_refused(&mut payload.error);
        }
        payload.proceed()
    }
}

/// The answer to an operation whose authentication or authorization panicked.
fn internal_failure() -> (GraphQLError, hive_router::http::StatusCode) {
    let (message, code) = INTERNAL_ERROR;
    (
        GraphQLError::from_message_and_code(message, code),
        hive_router::http::StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// Counts serialized bytes written to it and stops as soon as `limit` is exceeded.
struct LimitedByteCounter {
    count: usize,
    limit: usize,
}

impl LimitedByteCounter {
    fn add(&mut self, bytes: usize) -> bool {
        self.count = self.count.saturating_add(bytes);
        self.count <= self.limit
    }

    fn add_json_str(&mut self, value: &str) -> bool {
        if !self.add(2) {
            return false;
        }
        // Fast reject before inspecting escape bytes.
        if self.count.saturating_add(value.len()) > self.limit {
            self.count = self.limit.saturating_add(1);
            return false;
        }
        for byte in value.bytes() {
            let extra = match byte {
                b'"' | b'\\' | b'\x08' | b'\x0c' | b'\n' | b'\r' | b'\t' => 2,
                0x00..=0x1f => 6,
                _ => 1,
            };
            if !self.add(extra) {
                return false;
            }
        }
        true
    }
}

impl std::io::Write for LimitedByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.add(buf.len()) {
            return Err(std::io::Error::other("response byte limit exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Returns whether the serialized GraphQL response JSON (`data`, `errors`,
/// `extensions`) fits within `limit` bytes without allocating the output buffer.
fn graphql_response_within_bytes(
    data: &hive_router::executor::response::value::Value<'_>,
    errors: &[GraphQLError],
    extensions: &std::collections::HashMap<String, hive_router::sonic_rs::Value>,
    limit: usize,
) -> bool {
    use hive_router::executor::response::value::Value as ResponseValue;

    let mut counter = LimitedByteCounter { count: 0, limit };
    if !counter.add(r#"{"data":}"#.len()) {
        return false;
    }
    let mut pending = vec![data];
    while let Some(value) = pending.pop() {
        match value {
            ResponseValue::Null => {
                if !counter.add(4) {
                    return false;
                }
            }
            ResponseValue::Bool(value) => {
                if !counter.add(if *value { 4 } else { 5 }) {
                    return false;
                }
            }
            ResponseValue::I64(number) => {
                if serde_json::to_writer(&mut counter, number).is_err() {
                    return false;
                }
            }
            ResponseValue::U64(number) => {
                if serde_json::to_writer(&mut counter, number).is_err() {
                    return false;
                }
            }
            ResponseValue::F64(number) => {
                if serde_json::to_writer(&mut counter, number).is_err() {
                    return false;
                }
            }
            ResponseValue::String(text) => {
                if !counter.add_json_str(text) {
                    return false;
                }
            }
            ResponseValue::RawJson(raw) => {
                if !counter.add(raw.len()) {
                    return false;
                }
            }
            ResponseValue::Array(items) => {
                if !counter.add(2_usize.saturating_add(items.len().saturating_sub(1))) {
                    return false;
                }
                pending.extend(items.iter());
            }
            ResponseValue::Object(entries) => {
                if !counter.add(2_usize.saturating_add(entries.len().saturating_sub(1))) {
                    return false;
                }
                for (key, value) in entries {
                    if !counter.add_json_str(key) || !counter.add(1) {
                        return false;
                    }
                    pending.push(value);
                }
            }
        }
    }
    if !errors.is_empty()
        && (!counter.add(r#","errors":"#.len())
            || serde_json::to_writer(&mut counter, errors).is_err())
    {
        return false;
    }
    if !extensions.is_empty()
        && (!counter.add(r#","extensions":"#.len())
            || serde_json::to_writer(&mut counter, extensions).is_err())
    {
        return false;
    }
    counter.count <= limit
}

impl StaticGraphPlugin {
    /// Marks a router refusal raised before any subgraph request.
    fn refusal(&self, error: GraphQLError) -> GraphQLError {
        crate::outcome::refusal(error, self.runtime.refusal_outcome)
    }
}

struct AuthenticationRefreshTask {
    metrics: Arc<crate::metrics::RouterMetrics>,
    id: &'static str,
    provider: Arc<dyn AuthenticationProvider>,
    interval: std::time::Duration,
}

struct SchemaRefreshTask {
    lifecycle: Arc<GraphLifecycle>,
    interval: std::time::Duration,
}

#[hive_router::async_trait]
impl background_tasks::BackgroundTask for SchemaRefreshTask {
    fn id(&self) -> &str {
        "graphql-orm-router-schema-refresh"
    }

    async fn run(&self, token: background_tasks::CancellationToken) {
        loop {
            hive_router::tokio::select! {
                _ = token.cancelled() => return,
                _ = hive_router::tokio::time::sleep(self.interval) => {}
            }
            // Keep refresh cancellation-aware after the timer has fired. Dropping
            // the serialized refresh future before its one publication point
            // preserves the exact active snapshot during graceful shutdown.
            hive_router::tokio::select! {
                _ = token.cancelled() => return,
                // The lifecycle records failures in status and metrics.
                _ = contain("schema refresh", self.lifecycle.refresh()) => {}
            }
        }
    }
}

#[hive_router::async_trait]
impl background_tasks::BackgroundTask for AuthenticationRefreshTask {
    fn id(&self) -> &str {
        self.id
    }

    async fn run(&self, token: background_tasks::CancellationToken) {
        loop {
            hive_router::tokio::select! {
                _ = token.cancelled() => return,
                _ = hive_router::tokio::time::sleep(self.interval) => {
                    // The provider keeps its previous verification state on
                    // failure; record the failure without credential detail.
                    let refreshed = contain("authentication refresh", self.provider.refresh()).await;
                    if refreshed.is_none() {
                        self.metrics.authentication_refresh_failed();
                    }
                    if let Some(Err(error)) = refreshed {
                        self.metrics.authentication_refresh_failed();
                        tracing::warn!(
                            task = self.id,
                            kind = ?error.kind(),
                            "authentication verification refresh failed; keeping the previous state"
                        );
                    }
                }
            }
        }
    }
}

/// The private endpoint exists exactly when `subscriptions` is configured, so
/// only then does the refusal point clients at the public WebSocket gateway.
fn http_subscription_refusal(gateway_enabled: bool) -> GraphQLError {
    GraphQLError::from_message_and_code(
        if gateway_enabled {
            "subscriptions are not supported over HTTP; use the graphql-transport-ws WebSocket endpoint"
        } else {
            "subscriptions are not enabled on this router"
        },
        "SUBSCRIPTIONS_NOT_SUPPORTED",
    )
}

/// Whether any operation the request could select is a subscription.
fn may_select_subscription(
    document: &hive_router::graphql_tools::static_graphql::query::Document,
    operation_name: Option<&str>,
) -> bool {
    use hive_router::graphql_tools::static_graphql::query::OperationDefinition;
    selectable_operations(document, operation_name)
        .any(|operation| matches!(operation, OperationDefinition::Subscription(_)))
}

/// Every operation the request could select. With no operation name Hive
/// selects the first operation, and with a name it selects the first operation
/// of that name; both are subsets of this set.
fn selectable_operations<'a>(
    document: &'a hive_router::graphql_tools::static_graphql::query::Document,
    operation_name: Option<&'a str>,
) -> impl Iterator<Item = &'a hive_router::graphql_tools::static_graphql::query::OperationDefinition>
{
    use hive_router::graphql_tools::static_graphql::query::{Definition, OperationDefinition};
    document
        .definitions
        .iter()
        .filter_map(|definition| match definition {
            Definition::Operation(operation) => Some(operation),
            Definition::Fragment(_) => None,
        })
        .filter(move |operation| {
            let name = match operation {
                OperationDefinition::Query(query) => query.name.as_deref(),
                OperationDefinition::Mutation(mutation) => mutation.name.as_deref(),
                OperationDefinition::Subscription(subscription) => subscription.name.as_deref(),
                OperationDefinition::SelectionSet(_) => None,
            };
            operation_name.is_none_or(|selected| name == Some(selected))
        })
}

/// Whether any operation the request could select reads a root introspection
/// field (`__schema`, `__type`, or any other `__` field except `__typename`),
/// directly or through inline fragments and fragment spreads.
fn may_select_introspection(
    document: &hive_router::graphql_tools::static_graphql::query::Document,
    operation_name: Option<&str>,
) -> bool {
    use hive_router::graphql_tools::static_graphql::query::{
        Definition, OperationDefinition, Selection,
    };

    let fragments = document
        .definitions
        .iter()
        .filter_map(|definition| match definition {
            Definition::Fragment(fragment) => Some((fragment.name.as_str(), fragment)),
            Definition::Operation(_) => None,
        })
        .collect::<BTreeMap<_, _>>();
    selectable_operations(document, operation_name).any(|operation| {
        let root = match operation {
            OperationDefinition::Query(query) => &query.selection_set,
            OperationDefinition::Mutation(mutation) => &mutation.selection_set,
            OperationDefinition::Subscription(subscription) => &subscription.selection_set,
            OperationDefinition::SelectionSet(set) => set,
        };
        let mut visited = std::collections::BTreeSet::new();
        // Use an explicit stack so deeply nested inline fragments never turn
        // into call-stack depth before GraphQL validation enforces `max_depth`.
        let mut stack = vec![root];
        while let Some(set) = stack.pop() {
            for selection in &set.items {
                match selection {
                    Selection::Field(field) => {
                        if field.name.starts_with("__") && field.name != "__typename" {
                            return true;
                        }
                    }
                    Selection::InlineFragment(fragment) => {
                        stack.push(&fragment.selection_set);
                    }
                    Selection::FragmentSpread(spread) => {
                        if visited.insert(spread.fragment_name.as_str())
                            && let Some(fragment) = fragments.get(spread.fragment_name.as_str())
                        {
                            stack.push(&fragment.selection_set);
                        }
                    }
                }
            }
        }
        false
    })
}

fn invalid_bearer_response(
    payload: OnHttpRequestHookPayload<'_>,
    refusal_outcome: bool,
) -> OnHttpRequestHookResult<'_> {
    payload.end_with_graphql_error(
        crate::outcome::refusal(
            GraphQLError::from_message_and_code("invalid bearer credential", "UNAUTHENTICATED"),
            refusal_outcome,
        ),
        hive_router::http::StatusCode::UNAUTHORIZED,
    )
}

/// The text of a credential header, or `None` unless it is visible ASCII.
///
/// Ntex 4's own `to_str` accepts any UTF-8. The internal secret and connection
/// token need this too; [`strict_bearer_token`] checks bearer tokens itself.
pub(crate) fn credential_text(
    value: &hive_router::ntex::http::header::HeaderValue,
) -> Option<&str> {
    value
        .to_str()
        .ok()
        .filter(|text| text.bytes().all(|byte| matches!(byte, b' '..=b'~')))
}

/// The token of a `Bearer` credential, or `None` unless it is one visible
/// ASCII word. Every path that reaches an authentication provider uses this.
pub(crate) fn strict_bearer_token(authorization: &str) -> Option<&str> {
    let mut parts = authorization.split(' ');
    let scheme = parts.next()?;
    let token = parts.next()?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || !token.bytes().all(|byte| byte.is_ascii_graphic())
        || parts.next().is_some()
    {
        return None;
    }
    Some(token)
}

// Hive binds execution settings to each immutable graph generation. Derive all
// of them from the same private configuration as the server, before
// publication, so a setting can never apply to only one of the two.
fn build_graph_options(
    config: &RouterConfig,
) -> Result<crate::lifecycle::GraphOptions, RouterError> {
    let hive = build_hive_config(config, 0, None)?;
    let options =
        hive_router::plugins::hooks::on_supergraph_load::SupergraphOptions::try_from(&hive)
            .map_err(|error| {
                RouterError::new(
                    RouterErrorKind::InvalidConfiguration,
                    format!("failed to derive graph options: {error}"),
                )
            })?;
    Ok(crate::lifecycle::GraphOptions {
        hive: options,
        persisted_documents: config.persisted_documents.clone(),
    })
}

fn build_hive_config(
    config: &RouterConfig,
    runtime_id: u64,
    internal_subscription: Option<&InternalSubscriptionEndpoint>,
) -> Result<HiveRouterConfig, RouterError> {
    let plugin_config = StaticGraphPluginConfig { runtime_id };
    let mut request_rules = config
        .forwarded_headers
        .iter()
        .map(|name| json!({"propagate": {"named": name}}))
        .collect::<Vec<_>>();
    if config.authentication.is_some() {
        request_rules.push(json!({"propagate": {"named": "authorization"}}));
    }
    let mut plugins = BTreeMap::new();
    plugins.insert(
        STATIC_GRAPH_PLUGIN,
        json!({"enabled": true, "config": plugin_config}),
    );
    let websocket = internal_subscription.map_or_else(
        || json!({"enabled": false}),
        |endpoint| {
            json!({
                "enabled": true,
                "path": endpoint.path,
                "headers": {"source": "connection", "persist": false}
            })
        },
    );
    let subscriptions = config.subscriptions.as_ref().map_or_else(
        || json!({"enabled": false}),
        |subscriptions| {
            let subgraphs = config
                .subgraphs
                .iter()
                .filter_map(|subgraph| {
                    subgraph
                        .subscription_websocket_path
                        .as_ref()
                        .map(|path| (subgraph.name.clone(), json!({"path": path})))
                })
                .collect::<BTreeMap<_, _>>();
            json!({
                "enabled": true,
                "broadcast_capacity": subscriptions.broadcast_capacity,
                "subgraph_buffer_capacity": subscriptions.subgraph_buffer_capacity,
                "websocket": {"all": {}, "subgraphs": subgraphs}
            })
        },
    );
    let max_long_lived_clients = config
        .subscriptions
        .as_ref()
        .map_or(1_000, |subscriptions| subscriptions.max_connections);
    let value = json!({
        "persisted_documents": config.persisted_documents.as_ref().map_or_else(
            || json!({"enabled": false}), |documents| documents.hive_config()),
        "supergraph": {"source": "plugin"},
        // The router binds its public listener itself. Hive 0.3.27 reads
        // `http.host` only to bind the detached Prometheus exporter, so this
        // is the exporter's IP address: the public listener's IP unless the
        // host configured a separate scrape address.
        "http": {
            "host": config
                .telemetry
                .prometheus_listener(config.listener)
                .map_or(config.listener.ip(), |listener| listener.ip())
                .to_string(),
            "port": config.listener.port(),
            "graphql_endpoint": config.graphql_path,
        },
        "laboratory": {"enabled": false},
        // Hive 0.3 turns literal arguments into variables before planning. The
        // router's authorization, subscription projection, and Node lookup
        // read the arguments of the operation the client wrote, so keep it.
        "query_planner": {"arguments_to_variables": false},
        // Hive 0.3 also checks the contents of input objects. Generated
        // schemas expose 64-bit columns as `Int`, and a subgraph may accept a
        // field before this graph knows it, so both checks stay with the
        // subgraph that owns the type.
        "validation": {
            "disable_int_value_range_validation": true,
            "disable_unknown_input_fields_validation": true
        },
        "introspection": config.introspection,
        "headers": {"all": {"request": request_rules}},
        "websocket": websocket,
        "subscriptions": subscriptions,
        "traffic_shaping": {
            "all": {
                "request_timeout": format!("{}ms", config.subgraph_request_timeout.as_millis()),
                // Hive 0.3 turns on 30-second TCP keep-alive probes.
                "tcp_keepalive": null
            },
            "max_connections_per_host": config.max_subgraph_connections_per_host,
            "router": {
                "request_timeout": format!("{}ms", crate::deadlines::ceiling_ms(config)),
                // Hive 0.3 adds a separate ten-second body deadline. Keep the
                // whole request, including its body, under the one timeout
                // the host configured.
                "body_read_timeout": "0s",
                "max_long_lived_clients": max_long_lived_clients,
                "dedupe": {"enabled": false, "headers": {"include": ["authorization"]}}
            }
        },
        "limits": {
            "max_request_body_size": format!("{}B", config.request_limits.max_request_body_bytes),
            "max_request_header_size": format!("{}B", config.request_limits.max_request_header_bytes),
            "max_tokens": {"n": config.request_limits.max_parser_tokens},
            "max_depth": {
                "n": config.request_limits.max_depth,
                "ignore_introspection": false,
                "flatten_fragments": true
            },
            "max_aliases": {"n": config.request_limits.max_aliases},
            "max_directives": {"n": config.request_limits.max_directives}
        },
        "log": {
            "level": config.telemetry.log_level.as_str(),
            "format": if config.telemetry.json_logs { "json" } else { "text" },
            "log_internals": false
        },
        "telemetry": config.telemetry.prometheus_port.map_or_else(
            || json!({}),
            |port| json!({
                "metrics": {
                    "exporters": [{
                        "kind": "prometheus",
                        "enabled": true,
                        "port": port,
                        "path": config.telemetry.prometheus_path.as_str(),
                    }],
                    "instrumentation": {"instruments": metric_attribute_filters(&config.telemetry)}
                }
            }),
        ),
        "plugins": plugins,
    });
    serde_json::from_value::<HiveRouterConfig>(value).map_err(|error| {
        RouterError::new(
            RouterErrorKind::InvalidConfiguration,
            format!("failed to translate validated router configuration: {error}"),
        )
    })
}

/// Every Hive 0.3.27 metric that carries the client-chosen operation name.
/// A test pins this list against the engine's own metric catalogue.
const OPERATION_NAME_METRICS: [&str; 8] = {
    use hive_router::telemetry::metrics::catalog::names;
    [
        names::HTTP_SERVER_REQUEST_DURATION,
        names::HTTP_SERVER_REQUEST_BODY_SIZE,
        names::HTTP_SERVER_RESPONSE_BODY_SIZE,
        names::REQUEST_OVERHEAD_DURATION,
        names::REQUEST_EXTERNAL_WAIT_DURATION,
        names::COST_ESTIMATED,
        names::COST_ACTUAL,
        names::COST_DELTA,
    ]
};

/// Hive's per-instrument attribute filters: empty, the engine default, unless
/// the operator asked to omit the operation name.
fn metric_attribute_filters(telemetry: &crate::RouterTelemetryConfig) -> serde_json::Value {
    use hive_router::telemetry::metrics::catalog::labels::GRAPHQL_OPERATION_NAME;
    if !telemetry.omit_operation_name_from_metrics {
        return json!({});
    }
    OPERATION_NAME_METRICS
        .iter()
        .map(|name| {
            (
                (*name).to_owned(),
                json!({"attributes": {GRAPHQL_OPERATION_NAME: false}}),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StaticSubgraph;
    use hive_router::ntex;

    #[derive(Debug)]
    struct RejectingProvider;

    impl AuthenticationProvider for RejectingProvider {
        fn authenticate_bearer(
            &self,
            _token: &str,
        ) -> Result<AuthenticatedPrincipal, crate::AuthenticationError> {
            Err(crate::AuthenticationError::invalid_credential("rejected"))
        }
    }

    #[test]
    fn scheduled_authentication_refresh_failure_is_counted() {
        use background_tasks::BackgroundTask;
        use std::time::Duration;

        #[derive(Debug)]
        struct FailingRefresh(background_tasks::CancellationToken);

        impl AuthenticationProvider for FailingRefresh {
            fn authenticate_bearer(
                &self,
                token: &str,
            ) -> Result<AuthenticatedPrincipal, crate::AuthenticationError> {
                RejectingProvider.authenticate_bearer(token)
            }

            fn refresh(
                &self,
            ) -> futures::future::BoxFuture<'_, Result<(), crate::AuthenticationError>>
            {
                Box::pin(async {
                    self.0.cancel();
                    Err(crate::AuthenticationError::unavailable("refresh failed"))
                })
            }
        }

        let token = background_tasks::CancellationToken::new();
        let metrics = Arc::new(crate::metrics::RouterMetrics::default());
        let task = AuthenticationRefreshTask {
            id: "test-authentication-refresh",
            provider: Arc::new(FailingRefresh(token.clone())),
            metrics: metrics.clone(),
            interval: Duration::from_millis(1),
        };
        hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime")
            .block_on(task.run(token));
        assert_eq!(metrics.snapshot().authentication_refresh_failure_total(), 1);
    }

    #[test]
    fn authentication_refresh_task_survives_a_panic_and_retries_on_the_next_interval() {
        use std::time::Duration;

        use hive_router::background_tasks::BackgroundTask as _;

        #[derive(Debug)]
        struct PanickingOnceRefresh {
            calls: Arc<std::sync::atomic::AtomicUsize>,
            token: background_tasks::CancellationToken,
        }

        impl AuthenticationProvider for PanickingOnceRefresh {
            fn authenticate_bearer(
                &self,
                token: &str,
            ) -> Result<AuthenticatedPrincipal, crate::AuthenticationError> {
                RejectingProvider.authenticate_bearer(token)
            }

            fn refresh(
                &self,
            ) -> futures::future::BoxFuture<'_, Result<(), crate::AuthenticationError>>
            {
                Box::pin(async {
                    let call = self.calls.fetch_add(1, Ordering::AcqRel);
                    assert_ne!(call, 0, "synthetic key refresh failure");
                    self.token.cancel();
                    Ok(())
                })
            }
        }

        let token = background_tasks::CancellationToken::new();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let metrics = Arc::new(crate::metrics::RouterMetrics::default());
        let task = AuthenticationRefreshTask {
            id: "test-authentication-refresh-panic",
            provider: Arc::new(PanickingOnceRefresh {
                calls: calls.clone(),
                token: token.clone(),
            }),
            metrics: metrics.clone(),
            interval: Duration::from_secs(1),
        };
        hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("paused test runtime")
            .block_on(task.run(token));
        assert_eq!(calls.load(Ordering::Acquire), 2);
        assert_eq!(metrics.snapshot().authentication_refresh_failure_total(), 1);
    }

    #[test]
    fn schema_refresh_task_survives_a_panic_and_retries_on_the_next_interval() {
        use std::{
            io::{Read as _, Write as _},
            time::Duration,
        };

        use hive_router::background_tasks::BackgroundTask as _;

        const SDL: &str = "type Query { value: String! }";

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback SDL listener");
        let address = listener.local_addr().expect("listener address");
        let token = background_tasks::CancellationToken::new();
        let server_token = token.clone();
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_fetches = fetches.clone();
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_stopping = stopping.clone();
        let server = std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                if server_stopping.load(Ordering::Acquire) {
                    break;
                }
                let mut buffer = [0_u8; 1024];
                let _ = stream.read(&mut buffer);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{SDL}",
                    SDL.len()
                );
                let _ = stream.write_all(response.as_bytes());
                server_fetches.fetch_add(1, Ordering::AcqRel);
                server_token.cancel();
            }
        });

        let subgraph = StaticSubgraph::new(
            "products",
            format!("http://{address}/graphql"),
            format!("http://{address}/sdl"),
        );
        let fetched = vec![crate::lifecycle::FetchedSubgraph::for_test_sdl(
            &subgraph, SDL,
        )];
        let client = Client::builder().no_proxy().build().expect("schema client");
        let lifecycle = GraphLifecycle::new(
            &[subgraph],
            fetched,
            client,
            FetchLimits {
                max_sdl_bytes: 1024 * 1024,
                max_descriptor_bytes: 1024 * 1024,
                max_extension_payload_bytes: 1024 * 1024,
            },
            1,
            Duration::from_millis(10),
            Duration::from_secs(1),
            false,
            false,
            Default::default(),
            None,
        )
        .expect("lifecycle");
        lifecycle.panic_next_refresh();

        let task = SchemaRefreshTask {
            lifecycle: lifecycle.clone(),
            interval: Duration::from_secs(1),
        };
        hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .enable_io()
            .start_paused(true)
            .build()
            .expect("paused test runtime")
            .block_on(task.run(token));

        stopping.store(true, Ordering::Release);
        let _ = std::net::TcpStream::connect(address);
        server.join().expect("loopback SDL server thread");

        assert!(
            lifecycle.metrics().snapshot().schema_refresh_total() >= 2,
            "schema refresh task must run again after a contained panic"
        );
        assert!(
            fetches.load(Ordering::Acquire) >= 1,
            "recovery refresh must reach the schema source after the panic"
        );
        assert_eq!(lifecycle.load().graph.version, 1);
    }

    #[test]
    fn selected_policy_snapshot_releases_the_context_shard_before_renewal() {
        let context = Arc::new(hive_router::plugins::plugin_context::PluginContext::default());
        context.insert(SelectedRouterPolicy(None));
        let selected = selected_policy(&context).expect("selected policy snapshot");
        let (sent, received) = std::sync::mpsc::channel();
        let writer = context.clone();
        let renewal = std::thread::spawn(move || {
            // Write the same key to force a shard collision, independent of
            // DashMap's random hashing of the principal and policy type IDs.
            writer.insert(SelectedRouterPolicy(None));
            sent.send(()).unwrap();
        });
        let result = received.recv_timeout(std::time::Duration::from_secs(5));
        // Keep the snapshot alive through the write, just as both hooks do
        // while operation_principal replaces the connection's principal.
        assert!(selected.0.is_none());
        drop(selected);
        renewal.join().unwrap();
        result.expect("policy snapshot must not retain a context shard read lock");
    }

    #[test]
    fn selected_node_lookup_snapshot_releases_the_context_shard_before_renewal() {
        let context = Arc::new(hive_router::plugins::plugin_context::PluginContext::default());
        context.insert(SelectedNodeLookup(None));
        let selected = selected_node_lookup(&context).expect("selected node lookup snapshot");
        let (sent, received) = std::sync::mpsc::channel();
        let writer = context.clone();
        let renewal = std::thread::spawn(move || {
            // Write the same key to force a shard collision, independent of
            // DashMap's random hashing of the principal and lookup type IDs.
            writer.insert(SelectedNodeLookup(None));
            sent.send(()).unwrap();
        });
        let result = received.recv_timeout(std::time::Duration::from_secs(5));
        // Keep the snapshot alive through the write, just as the Node
        // subgraph hook does while it executes the lookup.
        assert!(selected.0.is_none());
        drop(selected);
        renewal.join().unwrap();
        result.expect("node lookup snapshot must not retain a context shard read lock");
    }

    #[test]
    fn selected_execution_targets_snapshot_releases_the_context_shard_before_renewal() {
        let context = Arc::new(hive_router::plugins::plugin_context::PluginContext::default());
        let targets = Arc::new(crate::lifecycle::ExecutionTargets::default());
        context.insert(SelectedExecutionTargets(targets.clone()));
        let selected =
            selected_execution_targets(&context).expect("selected execution targets snapshot");
        let (sent, received) = std::sync::mpsc::channel();
        let writer = context.clone();
        let renewal = std::thread::spawn(move || {
            writer.insert(SelectedExecutionTargets(targets));
            sent.send(()).unwrap();
        });
        let result = received.recv_timeout(std::time::Duration::from_secs(5));
        drop(selected);
        renewal.join().unwrap();
        result.expect("execution targets snapshot must not retain a context shard read lock");
    }

    #[test]
    fn selected_connection_continuity_snapshot_releases_the_context_shard_before_renewal() {
        let context = Arc::new(hive_router::plugins::plugin_context::PluginContext::default());
        let slot = Arc::new(InternalConnectionContinuity::default());
        context.insert(slot.clone());
        let selected =
            selected_connection_continuity(&context).expect("selected connection continuity");
        let (sent, received) = std::sync::mpsc::channel();
        let writer = context.clone();
        let renewal = std::thread::spawn(move || {
            writer.insert(slot);
            sent.send(()).unwrap();
        });
        let result = received.recv_timeout(std::time::Duration::from_secs(5));
        drop(selected);
        renewal.join().unwrap();
        result.expect("connection continuity snapshot must not retain a context shard read lock");
    }

    fn test_static_graph_plugin(internal: InternalSubscriptionEndpoint) -> StaticGraphPlugin {
        let subgraph = StaticSubgraph::new(
            "status",
            "http://127.0.0.1:4001/graphql",
            "http://127.0.0.1:4001/sdl",
        );
        let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
            .allow_plaintext_http(true)
            .allow_anonymous_development(true)
            .with_subgraph(subgraph.clone())
            .validate()
            .unwrap();
        let sdl = "extend schema @link(url: \"https://specs.apollo.dev/federation/v2.3\", import: [\"@key\"])\ntype Query { ok: Boolean! }";
        let fetched = vec![crate::lifecycle::FetchedSubgraph::for_test_sdl(
            &subgraph, sdl,
        )];
        let lifecycle = GraphLifecycle::new(
            &[subgraph],
            fetched,
            Client::new(),
            FetchLimits {
                max_sdl_bytes: config.max_sdl_bytes,
                max_descriptor_bytes: config.max_descriptor_bytes,
                max_extension_payload_bytes: config.max_extension_payload_bytes,
            },
            1,
            std::time::Duration::from_millis(1),
            std::time::Duration::from_secs(60),
            false,
            false,
            build_graph_options(&config).unwrap(),
            None,
        )
        .unwrap();
        StaticGraphPlugin {
            runtime: PluginRuntime {
                private_queries: None,
                lifecycle,
                authentication: None,
                admin_authentication: None,
                scope_matcher: Arc::new(crate::ExactScopeMatcher),
                internal_subscription: Some(internal),
                request_limits: crate::RequestLimits::default(),
                introspection: false,
                refusal_outcome: false,
                subgraph_error_masking: SubgraphErrorMasker::new(
                    crate::SubgraphErrorMasking::default(),
                )
                .unwrap(),
                subgraph_error_logger: Arc::new(SubgraphErrorLogger::new(
                    crate::SubgraphErrorLogConfig::default(),
                )),
                cache_memory: Arc::default(),
                websocket_early_refusal_bytes: crate::SubscriptionConfig::default()
                    .websocket_early_refusal_bytes(),
                strict_persisted_documents: false,
                persisted_documents_enabled: false,
                persisted_documents: None,
                verified_runtimes: Arc::new(VerifiedRuntimeCache::default()),
                engine_schema: Arc::new(OnceLock::new()),
            },
        }
    }

    fn read_response_json(mut response: hive_router::ntex::http::Response) -> serde_json::Value {
        use hive_router::ntex::http::body::ResponseBody;
        let bytes = match response.take_body() {
            ResponseBody::Body(body) => match body {
                hive_router::ntex::http::body::Body::Bytes(bytes) => bytes.to_vec(),
                other => panic!("unexpected response body variant: {other:?}"),
            },
            ResponseBody::Other(body) => match body {
                hive_router::ntex::http::body::Body::Bytes(bytes) => bytes.to_vec(),
                other => panic!("unexpected response other body variant: {other:?}"),
            },
        };
        serde_json::from_slice(&bytes).expect("JSON GraphQL error response")
    }

    #[hive_router::ntex::test]
    async fn private_bridge_rejects_missing_wrong_reused_and_duplicated_connection_tokens() {
        use hive_router::plugins::plugin_trait::StartControlFlow;

        let internal = InternalSubscriptionEndpoint::generate().unwrap();
        let plugin = test_static_graph_plugin(internal.clone());
        let (valid_token, _registered_slot, _guard) = internal.register_connection_for_test();
        assert_eq!(internal.pending_connection_count(), 1);

        async fn run_http(
            plugin: &StaticGraphPlugin,
            path: &str,
            headers: &[(&str, &str)],
        ) -> (
            Option<(hive_router::http::StatusCode, serde_json::Value)>,
            bool,
            bool,
        ) {
            let mut builder = web::test::TestRequest::get().uri(path);
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            let web_req = builder.to_srv_request();
            let context = hive_router::plugins::plugin_context::PluginContext::default();
            let request_context =
                hive_router::executor::request_context::SharedRequestContext::default()
                    .for_plugin::<hive_router::executor::hooks::OnHttpRequest>();
            let payload = OnHttpRequestHookPayload {
                router_http_request: web_req,
                context: &context,
                request_context,
            };
            let result = plugin.on_http_request(payload).await;
            let trusted = context.get_ref::<TrustedInternalSubscription>().is_some();
            let has_slot = selected_connection_continuity(&context).is_some();
            let response = match result.control_flow {
                StartControlFlow::Proceed => None,
                StartControlFlow::EndWithResponse(response) => {
                    let status = response.status();
                    Some((status, read_response_json(response)))
                }
                StartControlFlow::OnEnd(_) => panic!("unexpected OnEnd control flow"),
            };
            (response, trusted, has_slot)
        }

        // 1. Missing connection token on the private bridge is refused (401).
        let (response, trusted, has_slot) = run_http(
            &plugin,
            &internal.path,
            &[(INTERNAL_SUBSCRIPTION_HEADER, internal.secret())],
        )
        .await;
        let (status, body) = response.expect("missing connection token must be refused");
        assert_eq!(status, hive_router::http::StatusCode::UNAUTHORIZED);
        assert_eq!(body["errors"][0]["extensions"]["code"], "UNAUTHENTICATED");
        assert!(!trusted && !has_slot);
        assert_eq!(internal.pending_connection_count(), 1);

        // 2. Wrong connection token is refused without consuming the valid token.
        let (response, trusted, has_slot) = run_http(
            &plugin,
            &internal.path,
            &[
                (INTERNAL_SUBSCRIPTION_HEADER, internal.secret()),
                (INTERNAL_SUBSCRIPTION_CONNECTION_HEADER, "wrong-token"),
            ],
        )
        .await;
        let (status, _) = response.expect("wrong connection token must be refused");
        assert_eq!(status, hive_router::http::StatusCode::UNAUTHORIZED);
        assert!(!trusted && !has_slot);
        assert_eq!(internal.pending_connection_count(), 1);

        // 3. Duplicated connection token header is refused even when valid.
        let (response, trusted, has_slot) = run_http(
            &plugin,
            &internal.path,
            &[
                (INTERNAL_SUBSCRIPTION_HEADER, internal.secret()),
                (
                    INTERNAL_SUBSCRIPTION_CONNECTION_HEADER,
                    valid_token.as_str(),
                ),
                (
                    INTERNAL_SUBSCRIPTION_CONNECTION_HEADER,
                    valid_token.as_str(),
                ),
            ],
        )
        .await;
        let (status, _) = response.expect("duplicated connection token header must be refused");
        assert_eq!(status, hive_router::http::StatusCode::UNAUTHORIZED);
        assert!(!trusted && !has_slot);
        assert_eq!(internal.pending_connection_count(), 1);

        // 4. Public path ignores the connection token header and leaves the
        //    registered private token untouched.
        let (response, trusted, has_slot) = run_http(
            &plugin,
            "/graphql",
            &[
                (
                    INTERNAL_SUBSCRIPTION_CONNECTION_HEADER,
                    valid_token.as_str(),
                ),
                (INTERNAL_SUBSCRIPTION_CONNECTION_HEADER, "second-ignored"),
            ],
        )
        .await;
        assert!(
            response.is_none(),
            "public listener must ignore the internal connection token header"
        );
        assert!(!trusted && !has_slot);
        assert_eq!(
            internal.pending_connection_count(),
            1,
            "public request must never consume a registered private connection token"
        );

        // 5. Valid single-use token succeeds and removes the entry from the map.
        let (response, trusted, has_slot) = run_http(
            &plugin,
            &internal.path,
            &[
                (INTERNAL_SUBSCRIPTION_HEADER, internal.secret()),
                (
                    INTERNAL_SUBSCRIPTION_CONNECTION_HEADER,
                    valid_token.as_str(),
                ),
            ],
        )
        .await;
        assert!(response.is_none(), "valid single-use token must proceed");
        assert!(trusted && has_slot);
        assert_eq!(internal.pending_connection_count(), 0);

        // 6. Reusing the same token is refused (single-use).
        let (response, trusted, has_slot) = run_http(
            &plugin,
            &internal.path,
            &[
                (INTERNAL_SUBSCRIPTION_HEADER, internal.secret()),
                (
                    INTERNAL_SUBSCRIPTION_CONNECTION_HEADER,
                    valid_token.as_str(),
                ),
            ],
        )
        .await;
        let (status, _) = response.expect("reused connection token must be refused");
        assert_eq!(status, hive_router::http::StatusCode::UNAUTHORIZED);
        assert!(!trusted && !has_slot);
    }

    #[hive_router::ntex::test]
    async fn internal_subscription_params_refuses_missing_consumed_or_unscoped_binding() {
        use hive_router::plugins::hooks::on_graphql_params::OnGraphQLParamsStartHookPayload;
        use hive_router::plugins::plugin_context::RouterHttpRequest;
        use hive_router::plugins::plugin_trait::StartControlFlow;

        async fn run_params(
            plugin: &StaticGraphPlugin,
            router_req: &RouterHttpRequest<'_>,
            context: &hive_router::plugins::plugin_context::PluginContext,
        ) -> Option<(hive_router::http::StatusCode, serde_json::Value)> {
            let request_context =
                hive_router::executor::request_context::SharedRequestContext::default()
                    .for_plugin::<hive_router::executor::hooks::OnGraphqlParams>();
            let payload = OnGraphQLParamsStartHookPayload {
                router_http_request: router_req,
                context,
                request_context,
                body: hive_router::ntex::util::Bytes::from_static(
                    br#"{"query":"subscription { changed }"}"#,
                ),
                graphql_params: None,
            };
            match plugin.on_graphql_params(payload).await.control_flow {
                StartControlFlow::Proceed => None,
                StartControlFlow::EndWithResponse(response) => {
                    let status = response.status();
                    Some((status, read_response_json(response)))
                }
                StartControlFlow::OnEnd(_) => panic!("unexpected OnEnd control flow"),
            }
        }

        let internal = InternalSubscriptionEndpoint::generate().unwrap();
        let plugin = test_static_graph_plugin(internal.clone());
        let http_req = web::test::TestRequest::post()
            .uri(&internal.path)
            .to_http_request();
        let router_req = RouterHttpRequest::from(&http_req);

        // 1. Trusted internal subscription missing its continuity slot -> 503 SUBSCRIPTION_CONTINUITY_LOST.
        let missing_slot = hive_router::plugins::plugin_context::PluginContext::default();
        missing_slot.insert(TrustedInternalSubscription);
        let (status, body) = run_params(&plugin, &router_req, &missing_slot)
            .await
            .expect("missing continuity slot must fail closed");
        assert_eq!(status, hive_router::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["errors"][0]["extensions"]["code"],
            "SUBSCRIPTION_CONTINUITY_LOST"
        );

        // 2. Empty (already-consumed or never-installed) slot -> 503 SUBSCRIPTION_CONTINUITY_LOST.
        let slot = Arc::new(InternalConnectionContinuity::default());
        let empty_slot = hive_router::plugins::plugin_context::PluginContext::default();
        empty_slot.insert(TrustedInternalSubscription);
        empty_slot.insert(slot.clone());
        let (status, body) = run_params(&plugin, &router_req, &empty_slot)
            .await
            .expect("consumed continuity slot must fail closed");
        assert_eq!(status, hive_router::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["errors"][0]["extensions"]["code"],
            "SUBSCRIPTION_CONTINUITY_LOST"
        );

        // 3. Installed subscription binding outside REQUEST_IDENTIFIERS -> 503 SUBSCRIPTION_CONTINUITY_LOST
        //    and still wakes the bound oneshot so the gate does not hang.
        let (loss_tx, _loss_rx) = hive_router::tokio::sync::watch::channel(0_u64);
        let handle = internal.continuity.register_operation(loss_tx);
        let mut bound_rx = slot.install(Some(handle.id()));
        let (status, body) = run_params(&plugin, &router_req, &empty_slot)
            .await
            .expect("binding without REQUEST_IDENTIFIERS must fail closed");
        assert_eq!(status, hive_router::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["errors"][0]["extensions"]["code"],
            "SUBSCRIPTION_CONTINUITY_LOST"
        );
        assert!(
            bound_rx.try_recv().is_ok(),
            "refused binding must still release the subscribe gate"
        );

        // 4. Installed subscription binding inside REQUEST_IDENTIFIERS succeeds once,
        //    binds the request, and refuses a second call on the consumed slot.
        let mut bound_rx = slot.install(Some(handle.id()));
        let extractor =
            hive_router::telemetry::logging::request_id::RequestIdentifierExtractor::default();
        let ids = Arc::new(extractor.extract(
            &hive_router::http::HeaderMap::new(),
            &opentelemetry::Context::new(),
        ));
        let first = hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
            .scope(ids.clone(), run_params(&plugin, &router_req, &empty_slot))
            .await;
        assert!(first.is_none());
        assert!(bound_rx.try_recv().is_ok());
        assert!(internal.continuity.is_request_bound(&ids));

        let (status, body) = hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
            .scope(ids, run_params(&plugin, &router_req, &empty_slot))
            .await
            .expect("consumed slot must be refused on reuse");
        assert_eq!(status, hive_router::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["errors"][0]["extensions"]["code"],
            "SUBSCRIPTION_CONTINUITY_LOST"
        );
    }

    #[hive_router::ntex::test]
    async fn unbound_trusted_subscription_is_refused_in_on_graphql_analysis() {
        use hive_router::executor::execution::client_request_details::{
            ClientRequestDetails, JwtRequestDetails, OperationDetails, PathParams,
        };
        use hive_router::executor::execution::plan::CoerceVariablesPayload;
        use hive_router::executor::introspection::schema::SchemaMetadata;
        use hive_router::plugins::hooks::on_graphql_params::GraphQLParams;
        use hive_router::plugins::plugin_context::RouterHttpRequest;
        use hive_router::query_planner::ast::operation::OperationDefinition;
        use hive_router::query_planner::ast::selection_set::SelectionSet;
        use hive_router::query_planner::state::supergraph_state::OperationKind;

        #[allow(clippy::too_many_arguments)]
        async fn run_analysis<'a>(
            plugin: &'a StaticGraphPlugin,
            router_req: &'a RouterHttpRequest<'a>,
            context: &'a hive_router::plugins::plugin_context::PluginContext,
            operation: &'a OperationDefinition,
            client_details: Arc<ClientRequestDetails<'a>>,
            graphql_params: &'a GraphQLParams,
            schema_metadata: &'a SchemaMetadata,
            variable_payload: &'a CoerceVariablesPayload,
        ) -> OnGraphqlAnalysisHookResult {
            let request_context =
                hive_router::executor::request_context::SharedRequestContext::default()
                    .for_plugin::<hive_router::executor::hooks::OnGraphqlAnalysis>();
            let mut payload = OnGraphqlAnalysisHookPayload::new(
                router_req,
                context,
                request_context,
                operation,
                client_details,
                graphql_params,
                schema_metadata,
                variable_payload,
            );
            plugin.on_graphql_analysis(&mut payload).await
        }

        let internal = InternalSubscriptionEndpoint::generate().unwrap();
        let plugin = test_static_graph_plugin(internal.clone());
        let http_req = web::test::TestRequest::post()
            .uri(&internal.path)
            .to_http_request();
        let router_req = RouterHttpRequest::from(&http_req);
        let context = hive_router::plugins::plugin_context::PluginContext::default();
        context.insert(TrustedInternalSubscription);
        let operation = OperationDefinition {
            name: Some("Watch".to_owned()),
            operation_kind: Some(OperationKind::Subscription),
            selection_set: SelectionSet { items: Vec::new() },
            variable_definitions: None,
        };
        let method = hive_router::http::Method::POST;
        let uri: ntex::url::Url = internal.path.parse().unwrap();
        let client_details = Arc::new(ClientRequestDetails {
            method: &method,
            url: &uri,
            headers: Arc::new(hive_router::ntex::http::HeaderMap::new()),
            operation: OperationDetails {
                name: Some("Watch"),
                query: "subscription Watch { changed }",
                kind: "subscription",
            },
            jwt: Arc::new(JwtRequestDetails::Unauthenticated),
            path_params: PathParams::default(),
        });
        let graphql_params = GraphQLParams::default();
        let schema_metadata = SchemaMetadata::default();
        let variable_payload = CoerceVariablesPayload::default();

        // 1. Unbound trusted subscription outside REQUEST_IDENTIFIERS -> 503 SUBSCRIPTION_CONTINUITY_LOST.
        match run_analysis(
            &plugin,
            &router_req,
            &context,
            &operation,
            client_details.clone(),
            &graphql_params,
            &schema_metadata,
            &variable_payload,
        )
        .await
        {
            OnGraphqlAnalysisHookResult::EndWithResponse(output) => {
                assert_eq!(
                    output.status_code,
                    hive_router::http::StatusCode::SERVICE_UNAVAILABLE
                );
                let body: serde_json::Value = serde_json::from_slice(&output.body).unwrap();
                assert_eq!(
                    body["errors"][0]["extensions"]["code"],
                    "SUBSCRIPTION_CONTINUITY_LOST"
                );
            }
            OnGraphqlAnalysisHookResult::Proceed => {
                panic!("unbound trusted subscription outside REQUEST_IDENTIFIERS must be refused")
            }
        }

        // 2. Unbound trusted subscription inside an unbound REQUEST_IDENTIFIERS -> 503 SUBSCRIPTION_CONTINUITY_LOST.
        let extractor =
            hive_router::telemetry::logging::request_id::RequestIdentifierExtractor::default();
        let unbound_ids = Arc::new(extractor.extract(
            &hive_router::http::HeaderMap::new(),
            &opentelemetry::Context::new(),
        ));
        match hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
            .scope(
                unbound_ids,
                run_analysis(
                    &plugin,
                    &router_req,
                    &context,
                    &operation,
                    client_details.clone(),
                    &graphql_params,
                    &schema_metadata,
                    &variable_payload,
                ),
            )
            .await
        {
            OnGraphqlAnalysisHookResult::EndWithResponse(output) => {
                assert_eq!(
                    output.status_code,
                    hive_router::http::StatusCode::SERVICE_UNAVAILABLE
                );
                let body: serde_json::Value = serde_json::from_slice(&output.body).unwrap();
                assert_eq!(
                    body["errors"][0]["extensions"]["code"],
                    "SUBSCRIPTION_CONTINUITY_LOST"
                );
            }
            OnGraphqlAnalysisHookResult::Proceed => {
                panic!(
                    "unbound trusted subscription with unregistered REQUEST_IDENTIFIERS must be refused"
                )
            }
        }

        // 3. Once bound in continuity, the same subscription passes the continuity guard.
        let bound_ids = Arc::new(extractor.extract(
            &hive_router::http::HeaderMap::new(),
            &opentelemetry::Context::new(),
        ));
        let (loss_tx, _loss_rx) = hive_router::tokio::sync::watch::channel(0_u64);
        let handle = internal.continuity.register_operation(loss_tx);
        internal.continuity.bind_request(&bound_ids, handle.id());
        let bound_result = hive_router::telemetry::logging::request_id::REQUEST_IDENTIFIERS
            .scope(
                bound_ids,
                run_analysis(
                    &plugin,
                    &router_req,
                    &context,
                    &operation,
                    client_details,
                    &graphql_params,
                    &schema_metadata,
                    &variable_payload,
                ),
            )
            .await;
        assert!(
            matches!(bound_result, OnGraphqlAnalysisHookResult::Proceed),
            "bound trusted subscription should pass the continuity guard"
        );
    }

    #[test]
    fn persisted_documents_off_matches_previous_hive_configuration() {
        let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap());
        let actual = serde_json::to_value(build_hive_config(&config, 0, None).unwrap()).unwrap();
        let mut previous = actual.clone();
        previous
            .as_object_mut()
            .unwrap()
            .remove("persisted_documents");
        let previous: HiveRouterConfig = serde_json::from_value(previous).unwrap();
        assert_eq!(actual, serde_json::to_value(previous).unwrap());
    }

    #[test]
    fn private_hive_configuration_contains_only_approved_header_rules() {
        let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
            .allow_plaintext_http(true)
            .allow_anonymous_development(true)
            .with_subgraph(StaticSubgraph::new(
                "status",
                "http://status.test/graphql",
                "http://status.test/sdl",
            ))
            .forward_header("x-request-id")
            .validate()
            .unwrap();
        let hive = build_hive_config(&config, 7, None).unwrap();
        let serialized = serde_json::to_value(hive).unwrap();
        assert_eq!(
            serialized["headers"]["all"]["request"][0]["propagate"]["named"],
            "x-request-id"
        );
        assert_eq!(serialized["supergraph"]["source"], "plugin");
        assert_eq!(serialized["websocket"]["enabled"], false);
        assert_eq!(serialized["limits"]["max_request_body_size"], "1048576 B");
        assert_eq!(serialized["limits"]["max_request_header_size"], "65536 B");
        assert_eq!(serialized["limits"]["max_tokens"]["n"], 10_000);
        assert_eq!(serialized["limits"]["max_depth"]["n"], 20);
        assert_eq!(serialized["limits"]["max_aliases"]["n"], 50);
        assert_eq!(serialized["limits"]["max_directives"]["n"], 100);
        assert_eq!(serialized["log"]["format"], "json");
        assert_eq!(serialized["log"]["level"], "info");
        assert_eq!(
            serialized["traffic_shaping"]["all"]["request_timeout"],
            "30s"
        );
        assert_eq!(
            serialized["traffic_shaping"]["router"]["request_timeout"],
            "1m"
        );
        assert_eq!(
            serialized["traffic_shaping"]["max_connections_per_host"],
            100
        );
        assert!(
            serialized["telemetry"]["metrics"]["exporters"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    fn generated_hive_settings() -> (RouterConfig, serde_json::Value) {
        let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
            .allow_plaintext_http(true)
            .allow_anonymous_development(true)
            .with_subgraph(StaticSubgraph::new(
                "status",
                "http://status.test/graphql",
                "http://status.test/sdl",
            ));
        let settings = serde_json::to_value(build_hive_config(&config, 7, None).unwrap()).unwrap();
        (config, settings)
    }

    /// Hive's own authentication, exporters and remote services stay out of
    /// the router: it verifies credentials itself, and a host that configured
    /// nothing must not open a connection or a port it did not ask for.
    #[test]
    fn hive_authentication_exporters_and_remote_services_stay_off() {
        let (config, settings) = generated_hive_settings();
        let hive = build_hive_config(&config, 7, None).unwrap();
        assert!(!hive.jwt.is_jwt_auth_enabled());
        for absent in ["jwt", "coprocessor", "storages", "demand_control"] {
            assert!(
                settings.get(absent).is_none_or(serde_json::Value::is_null),
                "{absent} must stay unconfigured: {}",
                settings[absent]
            );
        }
        assert!(settings["telemetry"]["hive"].is_null());
        assert_eq!(settings["telemetry"]["tracing"]["exporters"], json!([]));
        assert_eq!(settings["telemetry"]["metrics"]["exporters"], json!([]));
        assert_eq!(settings["persisted_documents"]["enabled"], false);
        assert!(settings["persisted_documents"]["storage"].is_null());
        assert_eq!(settings["supergraph"], json!({"source": "plugin"}));
        assert_eq!(settings["laboratory"]["enabled"], false);
    }

    /// Settings Hive 0.3 added or turned on. Each keeps the behaviour the
    /// router had with Hive 0.2.19.
    #[test]
    fn hive_settings_added_after_0_2_keep_the_earlier_behaviour() {
        let (config, settings) = generated_hive_settings();
        for (pointer, expected) in [
            ("/query_planner/arguments_to_variables", json!(false)),
            (
                "/validation/disable_int_value_range_validation",
                json!(true),
            ),
            (
                "/validation/disable_unknown_input_fields_validation",
                json!(true),
            ),
            ("/traffic_shaping/all/tcp_keepalive", json!(null)),
            (
                "/traffic_shaping/all/automatic_persisted_queries",
                json!(false),
            ),
            ("/traffic_shaping/entity_reuse", json!(false)),
            ("/traffic_shaping/http_client_mode", json!("shared")),
            ("/traffic_shaping/router/body_read_timeout", json!("0s")),
            ("/defer/enabled", json!(false)),
            ("/websocket/permessage_deflate", json!(false)),
            ("/websocket/headers/upgrade", json!([])),
        ] {
            assert_eq!(settings.pointer(pointer), Some(&expected), "{pointer}");
        }
        let concurrency = &settings["traffic_shaping"]["router"]["concurrency_limit"];
        assert!(
            concurrency
                .get("max")
                .is_none_or(serde_json::Value::is_null)
        );

        // The graph generation plans with the same settings.
        let options = build_graph_options(&config).unwrap().hive;
        assert!(!options.query_planner.arguments_to_variables);
        assert!(!options.query_planner.entity_reuse);
        assert!(!options.query_planner.defer);
        assert_eq!(options.traffic_shaping.all.tcp_keepalive, None);
        assert_eq!(options.traffic_shaping.max_connections_per_host, 100);
        assert!(!options.persisted_documents.enabled);
    }

    #[test]
    fn private_hive_introspection_is_off_unless_enabled_and_always_depth_bounded() {
        let base = || {
            RouterConfig::new("127.0.0.1:4000".parse().unwrap())
                .allow_plaintext_http(true)
                .allow_anonymous_development(true)
                .with_subgraph(StaticSubgraph::new(
                    "status",
                    "http://status.test/graphql",
                    "http://status.test/sdl",
                ))
        };
        for (config, enabled) in [(base(), false), (base().with_introspection(true), true)] {
            let config = config.validate().unwrap();
            let serialized =
                serde_json::to_value(build_hive_config(&config, 3, None).unwrap()).unwrap();
            assert_eq!(serialized["introspection"], enabled);
            assert_eq!(
                serialized["limits"]["max_depth"]["ignore_introspection"],
                false
            );
        }
    }

    #[test]
    fn introspection_detection_covers_fragments_and_the_selected_operation() {
        let parse = |query: &str| {
            hive_router::graphql_tools::parser::parse_query::<String>(query)
                .unwrap()
                .into_static()
        };
        for (query, operation, expected) in [
            ("{ __schema { queryType { name } } }", None, true),
            ("{ item: __type(name: \"Query\") { name } }", None, true),
            ("{ __typename }", None, false),
            ("{ product(id: \"1\") { __typename id } }", None, false),
            (
                "{ ... on Query { __schema { types { name } } } }",
                None,
                true,
            ),
            (
                "query { ...Root } fragment Root on Query { ...Deep } fragment Deep on Query { __type(name: \"Query\") { name } }",
                None,
                true,
            ),
            (
                "query { ...Loop } fragment Loop on Query { ...Loop }",
                None,
                false,
            ),
            (
                "query Plain { __typename } query Schema { __schema { types { name } } }",
                Some("Plain"),
                false,
            ),
            (
                "query Plain { __typename } query Schema { __schema { types { name } } }",
                None,
                true,
            ),
        ] {
            assert_eq!(
                may_select_introspection(&parse(query), operation),
                expected,
                "{query} {operation:?}"
            );
        }
    }

    #[test]
    fn introspection_detection_handles_deeply_nested_inline_fragments_iteratively() {
        use hive_router::graphql_tools::{
            parser::Pos,
            static_graphql::query::{
                Definition, Document, Field, InlineFragment, OperationDefinition, Selection,
                SelectionSet,
            },
        };

        fn build_deep_inline_document(depth: usize, leaf_field: &str) -> Document {
            let mut set = SelectionSet {
                span: (Pos::default(), Pos::default()),
                items: vec![Selection::Field(Field {
                    position: Pos::default(),
                    alias: None,
                    name: leaf_field.to_owned(),
                    arguments: Vec::new(),
                    directives: Vec::new(),
                    selection_set: SelectionSet {
                        span: (Pos::default(), Pos::default()),
                        items: Vec::new(),
                    },
                })],
            };
            for _ in 0..depth {
                set = SelectionSet {
                    span: (Pos::default(), Pos::default()),
                    items: vec![Selection::InlineFragment(InlineFragment {
                        position: Pos::default(),
                        type_condition: None,
                        directives: Vec::new(),
                        selection_set: set,
                    })],
                };
            }
            Document {
                definitions: vec![Definition::Operation(OperationDefinition::SelectionSet(
                    set,
                ))],
            }
        }

        // Disassemble the nested AST iteratively so recursive Drop does not
        // exhaust the test thread's stack either.
        fn drop_iteratively(mut document: Document) {
            let mut stack = Vec::new();
            for definition in document.definitions.drain(..) {
                if let Definition::Operation(OperationDefinition::SelectionSet(set)) = definition {
                    stack.push(set);
                }
            }
            while let Some(mut set) = stack.pop() {
                for item in set.items.drain(..) {
                    if let Selection::InlineFragment(fragment) = item {
                        stack.push(fragment.selection_set);
                    }
                }
            }
        }

        let deep_introspection = build_deep_inline_document(100_000, "__schema");
        assert!(may_select_introspection(&deep_introspection, None));
        drop_iteratively(deep_introspection);

        let deep_typename = build_deep_inline_document(100_000, "__typename");
        assert!(!may_select_introspection(&deep_typename, None));
        drop_iteratively(deep_typename);
    }

    #[test]
    fn introspection_detection_follows_parsed_fragment_spread_chains_iteratively() {
        use hive_router::graphql_tools::parser::parse_query_with_token_limit;

        // The parser caps bracket nesting, but a flat chain of named fragments
        // (each one level deep) is bounded only by the parser token budget.
        // Each link `fragment F1 on Query { ...F2 }` is eight tokens.
        fn spread_chain(links: usize, leaf: &str) -> String {
            let mut text = String::from("query Q { ...F0 }\n");
            for index in 0..links {
                text.push_str(&format!(
                    "fragment F{index} on Query {{ ...F{} }}\n",
                    index + 1
                ));
            }
            text.push_str(&format!("fragment F{links} on Query {{ {leaf} }}\n"));
            text
        }
        let parse = |text: &str, token_limit: usize| {
            parse_query_with_token_limit::<String>(text, token_limit)
                .unwrap()
                .into_static()
        };

        // The longest chain the largest configurable `max_parser_tokens`
        // budget admits.
        let maximum_tokens = 1_000_000;
        RouterConfig::new("127.0.0.1:4000".parse().unwrap())
            .allow_plaintext_http(true)
            .allow_anonymous_development(true)
            .with_subgraph(StaticSubgraph::new(
                "status",
                "http://status.test/graphql",
                "http://status.test/sdl",
            ))
            .with_request_limits(crate::RequestLimits::new().with_max_parser_tokens(maximum_tokens))
            .validate()
            .unwrap();
        let budget_links = (maximum_tokens - 32) / 8;
        let document = parse(
            &spread_chain(budget_links, "__schema { queryType { name } }"),
            maximum_tokens,
        );
        assert!(may_select_introspection(&document, None));

        // A longer chain, parsed with a raised token limit.
        let document = parse(
            &spread_chain(200_000, "__schema { queryType { name } }"),
            2_000_000,
        );
        assert!(may_select_introspection(&document, None));
        let document = parse(&spread_chain(200_000, "__typename"), 2_000_000);
        assert!(!may_select_introspection(&document, None));

        // A fragment reached through two paths is still detected.
        let diamond = parse(
            "query Q { ...A ...B } fragment A on Query { ...C } fragment B on Query { ...C } \
             fragment C on Query { ... on Query { __type(name: \"Q\") { name } } }",
            10_000,
        );
        assert!(may_select_introspection(&diamond, None));

        // `@skip` is not evaluated, so a skipped introspection selection
        // still counts.
        let skipped = parse(
            "query Q { a: __typename ... @skip(if: true) { s: __schema { queryType { name } } } }",
            10_000,
        );
        assert!(may_select_introspection(&skipped, None));
    }

    #[test]
    fn private_hive_telemetry_translation_enables_only_explicit_export() {
        let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
            .allow_plaintext_http(true)
            .allow_anonymous_development(true)
            .with_subgraph(StaticSubgraph::new(
                "status",
                "http://status.test/graphql",
                "http://status.test/sdl",
            ))
            .with_telemetry(
                crate::RouterTelemetryConfig::new()
                    .with_log_level(crate::RouterLogLevel::Warn)
                    .with_prometheus(4900, "/internal/metrics"),
            )
            .validate()
            .unwrap();
        let serialized =
            serde_json::to_value(build_hive_config(&config, 9, None).unwrap()).unwrap();
        assert_eq!(serialized["log"]["format"], "json");
        assert_eq!(serialized["log"]["level"], "warn");
        assert_eq!(
            serialized["telemetry"]["metrics"]["exporters"][0]["kind"],
            "prometheus"
        );
        assert_eq!(
            serialized["telemetry"]["metrics"]["exporters"][0]["port"],
            4900
        );
        // Hive binds its detached exporter on `http.host`; by default that is
        // the public listener's IP address, exactly as before.
        assert_eq!(serialized["http"]["host"], "127.0.0.1");
        assert_eq!(serialized["http"]["port"], 4000);
    }

    #[test]
    fn operation_name_metric_filter_is_opt_in_and_covers_every_carrying_metric() {
        use hive_router::telemetry::metrics::catalog::{labels, labels_for};
        for name in OPERATION_NAME_METRICS {
            assert!(
                labels_for(name)
                    .is_some_and(|known| known.contains(&labels::GRAPHQL_OPERATION_NAME)),
                "{name} must carry the operation name in the pinned engine"
            );
        }
        let translate = |telemetry: crate::RouterTelemetryConfig| {
            let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
                .allow_plaintext_http(true)
                .allow_anonymous_development(true)
                .with_subgraph(StaticSubgraph::new(
                    "status",
                    "http://status.test/graphql",
                    "http://status.test/sdl",
                ))
                .with_telemetry(telemetry.with_prometheus(4900, "/metrics"))
                .validate()
                .unwrap();
            serde_json::to_value(build_hive_config(&config, 9, None).unwrap()).unwrap()
        };
        let default = translate(crate::RouterTelemetryConfig::new());
        assert_eq!(
            default["telemetry"]["metrics"]["instrumentation"]["instruments"],
            json!({}),
            "the default keeps every engine attribute"
        );
        let omitted =
            translate(crate::RouterTelemetryConfig::new().omit_operation_name_from_metrics(true));
        let instruments = &omitted["telemetry"]["metrics"]["instrumentation"]["instruments"];
        assert_eq!(
            instruments.as_object().unwrap().len(),
            OPERATION_NAME_METRICS.len()
        );
        for name in OPERATION_NAME_METRICS {
            assert_eq!(
                instruments[name]["attributes"][labels::GRAPHQL_OPERATION_NAME],
                false,
                "{instruments}"
            );
        }
    }

    #[test]
    fn private_hive_telemetry_translation_binds_an_explicit_scrape_address() {
        let config = |telemetry: crate::RouterTelemetryConfig| {
            RouterConfig::new("0.0.0.0:4000".parse().unwrap())
                .allow_plaintext_http(true)
                .allow_anonymous_development(true)
                .with_subgraph(StaticSubgraph::new(
                    "status",
                    "http://status.test/graphql",
                    "http://status.test/sdl",
                ))
                .with_telemetry(telemetry)
                .validate()
        };
        let separate = config(
            crate::RouterTelemetryConfig::new()
                .with_prometheus_listener("127.0.0.1:4900".parse().unwrap(), "/metrics"),
        )
        .unwrap();
        let serialized =
            serde_json::to_value(build_hive_config(&separate, 9, None).unwrap()).unwrap();
        assert_eq!(serialized["http"]["host"], "127.0.0.1");
        assert_eq!(serialized["http"]["port"], 4000);
        assert_eq!(
            serialized["telemetry"]["metrics"]["exporters"][0]["port"],
            4900
        );

        // Without metrics, the translation is unchanged.
        let disabled = config(crate::RouterTelemetryConfig::new()).unwrap();
        let serialized =
            serde_json::to_value(build_hive_config(&disabled, 9, None).unwrap()).unwrap();
        assert_eq!(serialized["http"]["host"], "0.0.0.0");
        assert_eq!(serialized["telemetry"]["metrics"]["exporters"], json!([]));

        // A separate address never relaxes the port rule: Hive attaches an
        // exporter that shares the public port to the public router instead.
        for port in [0, 4000] {
            let error = config(
                crate::RouterTelemetryConfig::new().with_prometheus_listener(
                    std::net::SocketAddr::new("127.0.0.2".parse().unwrap(), port),
                    "/metrics",
                ),
            )
            .unwrap_err();
            assert_eq!(error.kind(), RouterErrorKind::InvalidConfiguration);
        }
    }

    #[test]
    fn private_hive_subscription_transport_is_bounded_and_never_refreshes_credentials() {
        let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
            .allow_plaintext_http(true)
            .with_authentication_provider(Arc::new(RejectingProvider))
            .with_subscriptions(
                crate::SubscriptionConfig::new()
                    .with_max_connections(9)
                    .with_broadcast_capacity(7)
                    .with_subgraph_buffer_capacity(11),
            )
            .with_subgraph(
                StaticSubgraph::new(
                    "status",
                    "http://status.test/graphql",
                    "http://status.test/sdl",
                )
                .with_protocol_url("http://status.test/.well-known/graphql-router")
                .with_subscription_websocket_path("/events"),
            )
            .validate()
            .unwrap();
        let internal = InternalSubscriptionEndpoint::generate().unwrap();
        let hive = build_hive_config(&config, 7, Some(&internal)).unwrap();
        let serialized = serde_json::to_value(hive).unwrap();
        assert_eq!(serialized["websocket"]["enabled"], true);
        assert_eq!(serialized["websocket"]["headers"]["source"], "connection");
        assert_eq!(serialized["websocket"]["headers"]["persist"], false);
        assert_eq!(serialized["subscriptions"]["enabled"], true);
        assert_eq!(serialized["subscriptions"]["broadcast_capacity"], 7);
        assert_eq!(serialized["subscriptions"]["subgraph_buffer_capacity"], 11);
        assert_eq!(
            serialized["subscriptions"]["websocket"]["subgraphs"]["status"]["path"],
            "/events"
        );
        assert_eq!(
            serialized["traffic_shaping"]["router"]["max_long_lived_clients"],
            9
        );
        assert_eq!(
            serialized["traffic_shaping"]["router"]["dedupe"]["enabled"],
            false
        );
    }

    /// The refusal outcome (#764) marks an HTTP error `refused` when the
    /// request never reached the execute stage. With Hive's inbound request
    /// deduplication on, a request could receive another request's execution
    /// error without having executed itself, and that error would be marked
    /// `refused` after a write ran. Deduplication therefore stays disabled in
    /// every configuration, with and without the refusal outcome.
    #[test]
    fn inbound_deduplication_stays_disabled_for_the_refusal_outcome() {
        for refusal_outcome in [false, true] {
            let config = RouterConfig::new("127.0.0.1:4000".parse().unwrap())
                .allow_plaintext_http(true)
                .with_subgraph(StaticSubgraph::new(
                    "status",
                    "http://status.test/graphql",
                    "http://status.test/sdl",
                ))
                .with_refusal_outcome(refusal_outcome);
            let hive = build_hive_config(&config, 7, None).unwrap();
            let serialized = serde_json::to_value(hive).unwrap();
            assert_eq!(
                serialized["traffic_shaping"]["router"]["dedupe"]["enabled"], false,
                "refusal outcome {refusal_outcome}: inbound deduplication must stay disabled (#764)"
            );
        }
    }

    #[hive_router::ntex::test]
    async fn verified_runtime_cache_fast_path_serves_hits_without_slow_lock_and_preserves_poisoning()
     {
        let cache = Arc::new(VerifiedRuntimeCache::default());
        let active = crate::federation::build_active_graph(
            &[crate::federation::CandidateSubgraph::new(
                "products",
                "http://products.test/graphql",
                "type Query { ping: String }",
            )],
            1,
        )
        .unwrap();

        // Populate a verified version (1) and a poisoned version (2) under the slow lock.
        {
            let mut entries = cache.slow.lock().await;
            let installer: InstallVerifiedRuntime = Arc::new(|_| {});
            entries.insert(
                1,
                VerifiedRuntime {
                    owner: Arc::downgrade(&active),
                    install: Some(installer),
                },
            );
            entries.insert(
                2,
                VerifiedRuntime {
                    owner: Arc::downgrade(&active),
                    install: None,
                },
            );
            cache.publish_locked(&entries);
        }

        // Hold the slow-path mutex to prove fast-path reads never acquire it.
        let _held_slow = cache.slow.lock().await;
        assert!(
            matches!(cache.get_fast(1), Some(Some(_))),
            "verified version must hit lock-free ArcSwap fast path while slow lock is held"
        );
        assert!(
            matches!(cache.get_fast(2), Some(None)),
            "poisoned version must stay fail-closed on the lock-free fast path"
        );
        assert!(cache.get_fast(3).is_none());
    }

    #[test]
    fn graphql_response_byte_bound_counts_data_escapes_errors_and_extensions() {
        use hive_router::executor::response::value::Value as ResponseValue;
        use std::{borrow::Cow, collections::HashMap};

        let empty_extensions = HashMap::new();
        // `{"data":{"text":"a\nb"}}` -> 24 bytes (`\n` escapes to 2 bytes).
        let data =
            ResponseValue::Object(vec![("text", ResponseValue::String(Cow::Borrowed("a\nb")))]);
        assert!(graphql_response_within_bytes(
            &data,
            &[],
            &empty_extensions,
            24
        ));
        assert!(!graphql_response_within_bytes(
            &data,
            &[],
            &empty_extensions,
            23
        ));

        // Control characters below 0x20 escape to 6 bytes (`\u0001`).
        let ctrl = ResponseValue::Object(vec![("c", ResponseValue::String(Cow::Borrowed("\x01")))]);
        // `{"data":{"c":"\u0001"}}` -> 23 bytes.
        assert!(graphql_response_within_bytes(
            &ctrl,
            &[],
            &empty_extensions,
            23
        ));
        assert!(!graphql_response_within_bytes(
            &ctrl,
            &[],
            &empty_extensions,
            22
        ));

        // Errors and extensions count toward the bound.
        let errors = vec![GraphQLError::from_message_and_code("boom", "ERR")];
        let mut extensions = HashMap::new();
        extensions.insert("k".to_owned(), hive_router::sonic_rs::Value::from("value"));
        let full = serde_json::json!({
            "data": null,
            "errors": &errors,
            "extensions": {"k": "value"}
        })
        .to_string();
        assert!(graphql_response_within_bytes(
            &ResponseValue::Null,
            &errors,
            &extensions,
            full.len()
        ));
        assert!(!graphql_response_within_bytes(
            &ResponseValue::Null,
            &errors,
            &extensions,
            full.len() - 1
        ));
    }
}
