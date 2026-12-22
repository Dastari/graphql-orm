//! Request-local HTTP deadlines. Hive's outer timeout is static. When rules
//! exist it remains a hard ceiling, with the ordinary timer enforced around
//! the same handler until the authorized plan qualifies for an extension.

use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
    time::Duration,
};

use futures::stream::BoxStream;
use hive_router::{
    RouterAppState,
    executor::{
        execution::client_request_details::OperationDetails,
        executors::{
            common::{SubgraphExecutionRequest, SubgraphExecutor, SubgraphExecutorBoxedArc},
            error::SubgraphExecutorError,
        },
        response::subgraph_response::SubgraphResponse,
    },
    ntex::{
        self, Middleware,
        service::{Ctx, Service},
        web::{self, WebError, WebRequest, WebResponse},
    },
    pipeline::{
        header::{RequestAccepts, ResponseMode, StreamContentType},
        multipart_subscribe, sse,
    },
    plugins::{
        hooks::on_subgraph_execute::OnSubgraphExecuteStartHookPayload,
        plugin_context::{PluginContext, PluginRequestState},
    },
    query_planner::planner::plan_nodes::{PlanNode, QueryPlan},
    tokio::{self, time::Instant},
};
use sha2::{Digest, Sha256};

use crate::{RouterConfig, RouterError, RouterErrorKind, metrics::RouterMetrics};

/// A deadline for a named HTTP query or mutation in one exact document.
///
/// The router computes the lowercase SHA-256 of the resolved UTF-8 GraphQL
/// text. The selected operation name must also match, and every fetch in the
/// authorized plan must target a listed static subgraph. Variables may vary.
/// This grants no authority. WebSocket operations keep their existing limits.
///
/// Public and fetch budgets must each be at least the corresponding ordinary
/// timeout and at most 300000 ms, or the higher limit set with
/// [`RouterConfig::with_max_operation_deadline`]. The public budget must fit
/// the fetch budget plus a positive allowance for returning the response. Only
/// one rule per document and operation is allowed.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationDeadline {
    document_sha256: String,
    operation_name: String,
    subgraphs: Vec<String>,
    public_request_timeout_ms: u64,
    subgraph_request_timeout_ms: u64,
    return_transport_ms: u64,
}

impl OperationDeadline {
    /// Creates a rule for [`RouterConfig::with_operation_deadline`].
    /// All three time values are in milliseconds.
    pub fn new(
        document_sha256: impl Into<String>,
        operation_name: impl Into<String>,
        subgraphs: impl IntoIterator<Item = impl Into<String>>,
        public_request_timeout_ms: u64,
        subgraph_request_timeout_ms: u64,
        return_transport_ms: u64,
    ) -> Self {
        Self {
            document_sha256: document_sha256.into(),
            operation_name: operation_name.into(),
            subgraphs: subgraphs.into_iter().map(Into::into).collect(),
            public_request_timeout_ms,
            subgraph_request_timeout_ms,
            return_transport_ms,
        }
    }

    fn covers(&self, node: &PlanNode) -> bool {
        match node {
            PlanNode::Fetch(node) => self.subgraphs.contains(&node.service_name),
            PlanNode::BatchFetch(node) => self.subgraphs.contains(&node.service_name),
            PlanNode::Flatten(node) => self.covers(&node.node),
            PlanNode::Sequence(node) => {
                !node.nodes.is_empty() && node.nodes.iter().all(|n| self.covers(n))
            }
            PlanNode::Parallel(node) => {
                !node.nodes.is_empty() && node.nodes.iter().all(|n| self.covers(n))
            }
            PlanNode::Subscription(_) | PlanNode::Defer(_) => false,
        }
    }
}

/// What a rule may ask for without `maxOperationDeadlineMs`.
pub(crate) const DEFAULT_MAX_DEADLINE: Duration = Duration::from_secs(300);
/// What `maxOperationDeadlineMs` may allow. Such an operation holds a client
/// connection and a subgraph connection slot for the whole time, and a restart
/// waits for it for at most a minute, so there has to be a limit.
const HARD_MAX_DEADLINE: Duration = Duration::from_secs(1800);

pub(crate) fn validate(config: &RouterConfig, names: &BTreeSet<String>) -> Result<(), RouterError> {
    let invalid = |message: &str| RouterError::new(RouterErrorKind::InvalidConfiguration, message);
    let longest = config.max_operation_deadline;
    if !(DEFAULT_MAX_DEADLINE..=HARD_MAX_DEADLINE).contains(&longest) {
        return Err(invalid(
            "maximum operation deadline must be between 300000 and 1800000 ms",
        ));
    }
    let mut seen = BTreeSet::new();
    for rule in &config.operation_deadlines {
        if rule.document_sha256.len() != 64
            || !rule
                .document_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(invalid(
                "operation deadline requires a lowercase SHA-256 document digest",
            ));
        }
        if rule.operation_name.is_empty()
            || !rule.operation_name.bytes().enumerate().all(|(i, c)| {
                c == b'_' || c.is_ascii_alphabetic() || (i != 0 && c.is_ascii_digit())
            })
        {
            return Err(invalid(
                "operation deadline requires a GraphQL operation name",
            ));
        }
        if !seen.insert((&rule.document_sha256, &rule.operation_name)) {
            return Err(invalid("duplicate operation deadline"));
        }
        let mut destinations = BTreeSet::new();
        if rule.subgraphs.is_empty()
            || !rule
                .subgraphs
                .iter()
                .all(|name| names.contains(name) && destinations.insert(name))
        {
            return Err(invalid(
                "operation deadline requires distinct static subgraphs",
            ));
        }
        let public = Duration::from_millis(rule.public_request_timeout_ms);
        let fetch = Duration::from_millis(rule.subgraph_request_timeout_ms);
        if public > longest || fetch > longest {
            let mut message = format!(
                "operation deadlines must be at most {} ms",
                longest.as_millis()
            );
            if longest < HARD_MAX_DEADLINE {
                message.push_str(&format!(
                    "; maxOperationDeadlineMs can raise this to at most {} ms",
                    HARD_MAX_DEADLINE.as_millis()
                ));
            }
            return Err(invalid(&message));
        }
        if public < config.public_request_timeout
            || fetch < config.subgraph_request_timeout
            || rule.return_transport_ms == 0
            || public.saturating_sub(fetch) < Duration::from_millis(rule.return_transport_ms)
        {
            return Err(invalid(
                "operation deadlines must be at least the ordinary timeouts, with positive return transport time after the fetch",
            ));
        }
    }
    Ok(())
}

pub(crate) fn ceiling_ms(config: &RouterConfig) -> u128 {
    config
        .operation_deadlines
        .iter()
        .map(|rule| u128::from(rule.public_request_timeout_ms))
        .fold(config.public_request_timeout.as_millis(), u128::max)
}

#[derive(Clone)]
pub(crate) struct DeadlineLayer {
    rules: Arc<[OperationDeadline]>,
    ordinary: Option<Duration>,
    metrics: Arc<RouterMetrics>,
}

impl DeadlineLayer {
    pub(crate) fn new(config: &RouterConfig, metrics: Arc<RouterMetrics>) -> Self {
        Self {
            rules: config.operation_deadlines.clone().into(),
            ..Self::ordinary_only(config, metrics)
        }
    }

    // Embedded queries share Hive's raised ceiling but never qualify for
    // a public rule. With no rules configured Hive still owns both timers.
    pub(crate) fn ordinary_only(config: &RouterConfig, metrics: Arc<RouterMetrics>) -> Self {
        Self {
            rules: Arc::default(),
            ordinary: (!config.operation_deadlines.is_empty())
                .then_some(config.public_request_timeout),
            metrics,
        }
    }
}

struct RequestClock {
    rules: Arc<[OperationDeadline]>,
    started: Instant,
    ordinary_end: Instant,
    candidate: OnceLock<usize>,
    active: OnceLock<usize>,
}

fn clock(context: &PluginContext) -> Option<Arc<RequestClock>> {
    context
        .get_ref::<Arc<RequestClock>>()
        .map(|entry| Arc::clone(&entry))
}

// Hive has resolved persisted documents and selected the operation. Never
// use the supplied document id, an unvalidated name or a planner cache key.
pub(crate) fn identify(context: &PluginContext, operation: &OperationDetails<'_>) {
    let (Some(clock), Some(name)) = (clock(context), operation.name) else {
        return;
    };
    if !matches!(operation.kind, "query" | "mutation") {
        return;
    }
    let digest = format!("{:x}", Sha256::digest(operation.query.as_bytes()));
    if let Some(index) = clock
        .rules
        .iter()
        .position(|rule| rule.document_sha256 == digest && rule.operation_name == name)
    {
        let _ = clock.candidate.set(index);
    }
}

// Only called on the proceed path after variable-aware authorization.
pub(crate) fn activate(context: &PluginContext, plan: &QueryPlan) {
    let Some(clock) = clock(context) else { return };
    if let Some(&index) = clock.candidate.get()
        && plan
            .node()
            .is_some_and(|node| clock.rules[index].covers(node))
        && Instant::now() < clock.ordinary_end
    {
        let _ = clock.active.set(index);
    }
}

pub(crate) fn apply_fetch(payload: &mut OnSubgraphExecuteStartHookPayload<'_>) {
    let Some(clock) = clock(payload.context) else {
        return;
    };
    let Some(&index) = clock.active.get() else {
        return;
    };
    let rule = &clock.rules[index];
    if !rule.subgraphs.iter().any(|s| s == payload.subgraph_name) {
        return;
    }
    // A scoped fetch must never join an ordinary in-flight fetch or lend
    // its longer timeout to one. Keep Hive's original executor and hooks.
    payload.execution_request.dedupe = false;
    payload.executor =
        TimedFetch::new(rule, clock.started, payload.executor.clone()).to_boxed_arc();
}

struct TimedFetch {
    inner: SubgraphExecutorBoxedArc,
    timeout: Duration,
    cutoff: Instant,
}

impl TimedFetch {
    fn new(rule: &OperationDeadline, started: Instant, inner: SubgraphExecutorBoxedArc) -> Self {
        Self {
            inner,
            timeout: Duration::from_millis(rule.subgraph_request_timeout_ms),
            cutoff: started
                + Duration::from_millis(rule.public_request_timeout_ms - rule.return_transport_ms),
        }
    }
}

async fn execute_until<T>(
    end: Instant,
    fetch: impl Future<Output = T>,
) -> Result<T, tokio::time::error::Elapsed> {
    // Tokio polls the inner future before the timer, even on a late wake.
    // Check every poll so an expired slot waiter cannot proceed to dispatch.
    let mut fetch = std::pin::pin!(fetch);
    let guarded = std::future::poll_fn(|cx| {
        if Instant::now() >= end {
            return std::task::Poll::Pending;
        }
        fetch.as_mut().poll(cx)
    });
    tokio::time::timeout_at(end, guarded).await
}

#[hive_router::async_trait]
impl SubgraphExecutor for TimedFetch {
    fn executor_name(&self) -> &str {
        self.inner.executor_name()
    }
    fn endpoint(&self) -> &hive_router::http::Uri {
        self.inner.endpoint()
    }

    async fn execute<'a>(
        &self,
        request: SubgraphExecutionRequest<'a>,
        _: Option<Duration>,
        state: Option<&'a PluginRequestState<'a>>,
    ) -> Result<SubgraphResponse<'static>, SubgraphExecutorError> {
        let now = Instant::now();
        let end = self.cutoff.min(now + self.timeout);
        let timeout = end.saturating_duration_since(now);
        // The transport's timeout starts after its request hooks. Include
        // those hooks and the slot wait in our absolute budget as well.
        execute_until(end, self.inner.execute(request, Some(timeout), state)).await?
    }

    async fn subscribe<'a>(
        &self,
        request: SubgraphExecutionRequest<'a>,
        timeout: Option<Duration>,
    ) -> Result<
        BoxStream<'static, Result<SubgraphResponse<'static>, SubgraphExecutorError>>,
        SubgraphExecutorError,
    > {
        self.inner.subscribe(request, timeout).await
    }
}

impl<S> Middleware<S, RouterAppState> for DeadlineLayer {
    type Service = DeadlineService<S>;
    fn create(&self, _: &RouterAppState, service: S) -> Self::Service {
        DeadlineService {
            layer: self.clone(),
            service,
        }
    }
}

pub(crate) struct DeadlineService<S> {
    layer: DeadlineLayer,
    service: S,
}

impl<S> Service<RouterAppState, WebRequest<()>> for DeadlineService<S>
where
    S: Service<RouterAppState, WebRequest<()>, Res = WebResponse, Error = WebError<RouterAppState>>,
{
    type Res = WebResponse;
    type Error = S::Error;
    ntex::forward!(RouterAppState, service);

    async fn call(
        &self,
        req: WebRequest<()>,
        ctx: Ctx<'_, Self, RouterAppState>,
    ) -> Result<Self::Res, Self::Error> {
        let Some(ordinary) = self.layer.ordinary else {
            return ctx.call(&self.service, req).await;
        };
        if matches!(req.path(), "/health" | "/readiness") {
            return ctx.call(&self.service, req).await;
        }
        let (request, body, state) = req.into_parts();
        let context = request.extensions().get::<Arc<PluginContext>>().cloned();
        if context
            .as_ref()
            .is_some_and(|context| context.contains::<crate::server::TrustedInternalSubscription>())
        {
            return ctx
                .call(&self.service, WebRequest::from_parts(request, body, state))
                .await;
        }
        let started = Instant::now();
        let clock = Arc::new(RequestClock {
            rules: self.layer.rules.clone(),
            started,
            ordinary_end: started + ordinary,
            candidate: OnceLock::new(),
            active: OnceLock::new(),
        });
        if let Some(context) = context
            && !clock.rules.is_empty()
        {
            context.insert(clock.clone());
        }
        let mode = request.negotiate(false).unwrap_or_default();
        let req = WebRequest::from_parts(request, body, state);
        clock
            .run(&self.layer.metrics, mode, ctx.call(&self.service, req))
            .await
            .map_err(WebError::from_err)?
    }
}

impl RequestClock {
    async fn run<T>(
        &self,
        metrics: &RouterMetrics,
        mode: ResponseMode,
        handler: impl Future<Output = T>,
    ) -> Result<T, Expired> {
        let mut handler = std::pin::pin!(handler);
        let mut timer = std::pin::pin!(tokio::time::sleep_until(self.ordinary_end));
        std::future::poll_fn(|cx| {
            // Authorization can extend the deadline during a handler poll.
            // Keep the original start even if that poll crossed the ordinary limit.
            let end = self.active.get().map_or(self.ordinary_end, |&index| {
                self.started + Duration::from_millis(self.rules[index].public_request_timeout_ms)
            });
            if timer.deadline() != end {
                timer.as_mut().reset(end);
            }
            // Sleep wakes a parked handler. A ready handler can wake before
            // the timer driver processes expiry, so also check the clock.
            if timer.as_mut().poll(cx).is_ready() || Instant::now() >= end {
                return std::task::Poll::Ready(None);
            }
            handler.as_mut().poll(cx).map(Some)
        })
        .await
        .ok_or_else(|| {
            metrics.graphql_error();
            Expired(mode)
        })
    }
}

// Routing consumes the request, so use the negotiated format retained before
// dispatch. As in Hive, a timeout never attests to pre-execution refusal.
#[derive(Debug, thiserror::Error)]
#[error("Request timed out")]
struct Expired(ResponseMode);

impl web::WebResponseError<RouterAppState, web::DefaultError> for Expired {
    fn error_response(&self, _: &RouterAppState) -> web::HttpResponse {
        let data = br#"{"errors":[{"message":"Request timed out","extensions":{"code":"GATEWAY_TIMEOUT"}}]}"#.to_vec();
        if let Some(content) = self.0.single_content_type() {
            return web::HttpResponse::GatewayTimeout()
                .content_type(content.as_ref())
                .body(data);
        }
        let stream = futures::stream::iter([data]);
        let mut response = web::HttpResponse::Ok();
        match self.0.stream_content_type() {
            Some(StreamContentType::SSE) => response
                .content_type(sse::SSE_HEADER)
                .streaming(sse::create_stream(stream, sse::HEARTBEAT_INTERVAL)),
            Some(StreamContentType::ApolloMultipartHTTP) => response
                .content_type(multipart_subscribe::APOLLO_MULTIPART_HTTP_CONTENT_TYPE)
                .streaming(multipart_subscribe::create_apollo_multipart_http_stream(
                    stream,
                    sse::HEARTBEAT_INTERVAL,
                )),
            _ => response
                .content_type(multipart_subscribe::INCREMENTAL_DELIVERY_CONTENT_TYPE)
                .streaming(multipart_subscribe::create_incremental_delivery_stream(
                    stream,
                )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RouterFileConfig;
    use serde_json::{Value, json};

    fn check_http_resume(authorized: bool, resume_ms: u64, expired: bool) {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let started = Instant::now();
                let clock = RequestClock {
                    started,
                    ordinary_end: started + Duration::from_secs(1),
                    rules: Arc::new([OperationDeadline::new(
                        "a".repeat(64),
                        "Read",
                        ["products"],
                        2000,
                        1500,
                        200,
                    )]),
                    candidate: OnceLock::new(),
                    active: OnceLock::new(),
                };
                let metrics = RouterMetrics::default();
                let resumed = std::cell::Cell::new(false);
                let (release, wait) = tokio::sync::oneshot::channel();
                let handler = async {
                    if authorized {
                        clock.active.set(0).unwrap();
                    }
                    wait.await.unwrap();
                    resumed.set(true);
                };
                let mut request =
                    std::pin::pin!(clock.run(&metrics, ResponseMode::default(), handler));
                assert!(futures::poll!(&mut request).is_pending());
                // Poll the clock advance once to move time without giving the
                // runtime a chance to process its timer queue.
                let mut advance =
                    std::pin::pin!(tokio::time::advance(Duration::from_millis(resume_ms)));
                assert!(futures::poll!(&mut advance).is_pending());
                release.send(()).unwrap();
                let result = futures::poll!(&mut request);
                assert_eq!(resumed.get(), !expired);
                assert_eq!(
                    metrics.snapshot().graphql_errors_total(),
                    u64::from(expired)
                );
                assert!(result.is_ready());
                assert_eq!(
                    matches!(result, std::task::Poll::Ready(Err(Expired(_)))),
                    expired
                );
            });
    }

    #[test]
    fn ordinary_http_deadline_precedes_a_late_handler_wake() {
        check_http_resume(false, 1100, true);
    }

    #[test]
    fn extended_http_deadline_precedes_a_late_handler_wake() {
        check_http_resume(true, 2100, true);
    }

    #[test]
    fn authorized_http_handler_can_resume_during_its_extension() {
        check_http_resume(true, 1100, false);
    }

    #[test]
    fn queued_mutation_cannot_dispatch_during_the_return_reserve() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let start = Instant::now();
                let cutoff = start + Duration::from_secs(2);
                let public_end = cutoff + Duration::from_secs(1);
                let (release, slot) = tokio::sync::oneshot::channel();
                let dispatched = std::cell::Cell::new(false);
                let mut fetch = std::pin::pin!(execute_until(cutoff, async {
                    slot.await.unwrap();
                    dispatched.set(true);
                }));
                assert!(futures::poll!(&mut fetch).is_pending());
                // Both admission and expiry are ready on the next poll.
                tokio::time::advance(Duration::from_millis(2100)).await;
                release.send(()).unwrap();
                let result = fetch.await.map_err(SubgraphExecutorError::from);
                assert!(!dispatched.get());
                assert!(matches!(
                    result,
                    Err(SubgraphExecutorError::RequestTimeout(_))
                ));
                assert!(Instant::now() < public_end);
            });
    }

    fn paused<T>(test: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(test)
    }

    /// Answers after a delay, like a subgraph that sends nothing before that.
    struct SlowSubgraph(Duration, hive_router::http::Uri);

    #[hive_router::async_trait]
    impl SubgraphExecutor for SlowSubgraph {
        fn executor_name(&self) -> &str {
            "products"
        }
        fn endpoint(&self) -> &hive_router::http::Uri {
            &self.1
        }
        async fn execute<'a>(
            &self,
            _: SubgraphExecutionRequest<'a>,
            _: Option<Duration>,
            _: Option<&'a PluginRequestState<'a>>,
        ) -> Result<SubgraphResponse<'static>, SubgraphExecutorError> {
            tokio::time::sleep(self.0).await;
            Ok(SubgraphResponse::default())
        }
        async fn subscribe<'a>(
            &self,
            _: SubgraphExecutionRequest<'a>,
            _: Option<Duration>,
        ) -> Result<
            BoxStream<'static, Result<SubgraphResponse<'static>, SubgraphExecutorError>>,
            SubgraphExecutorError,
        > {
            unreachable!("operation deadlines never cover subscriptions")
        }
    }

    async fn fetch_after(
        rule: &OperationDeadline,
        started: Instant,
        delay_ms: u64,
    ) -> Result<(), SubgraphExecutorError> {
        let subgraph = SlowSubgraph(
            Duration::from_millis(delay_ms),
            hive_router::http::Uri::from_static("http://127.0.0.1:4100/graphql"),
        );
        let request = SubgraphExecutionRequest {
            query: "mutation { rename }",
            document_name_write_pos: 8,
            dedupe: false,
            operation_name: None,
            variables: None,
            headers: Default::default(),
            raw_variable_values: None,
            extensions: None,
            custom_scalar_paths: None,
            response_shape: None,
            connection_fingerprint: None,
            query_hash: None,
            is_query: false,
        };
        TimedFetch::new(rule, started, subgraph.to_boxed_arc())
            .execute(request, None, None)
            .await
            .map(drop)
    }

    fn long_rule(public: u64, fetch: u64) -> Value {
        json!({
            "documentSha256": "a".repeat(64),
            "operationName":"Long",
            "subgraphs":["products"],
            "publicRequestTimeoutMs":public,
            "subgraphRequestTimeoutMs":fetch,
            "returnTransportMs":5000
        })
    }

    #[test]
    fn longer_deadlines_need_the_opt_in_and_keep_a_hard_maximum() {
        let with_limit = |limit: Value, public, fetch| {
            prepare_with(
                json!([long_rule(public, fetch)]),
                json!({"maxOperationDeadlineMs": limit}),
            )
        };
        // Exactly the old limits without the setting.
        assert!(prepare(json!([long_rule(300_000, 295_000)])).is_ok());
        for (public, fetch) in [(300_001, 295_000), (390_000, 361_000)] {
            let error = prepare(json!([long_rule(public, fetch)])).unwrap_err();
            assert!(error.to_string().contains("at most 300000 ms"), "{error}");
        }
        // At the configured limit and just beyond it.
        let config = with_limit(json!(390_000), 390_000, 361_000).unwrap();
        assert_eq!(ceiling_ms(&config), 390_000);
        assert_eq!(config.public_request_timeout, Duration::from_secs(60));
        assert_eq!(config.subgraph_request_timeout, Duration::from_secs(30));
        let error = with_limit(json!(390_000), 390_001, 361_000).unwrap_err();
        assert!(error.to_string().contains("at most 390000 ms"), "{error}");
        assert!(error.to_string().contains("can raise this"), "{error}");
        assert!(with_limit(json!(390_000), 390_000, 385_000).is_ok());
        assert!(with_limit(json!(390_000), 390_000, 385_001).is_err());
        // More than ten minutes, which also needs the setting.
        let config = with_limit(json!(1_200_000), 1_126_000, 1_111_000).unwrap();
        assert_eq!(ceiling_ms(&config), 1_126_000);
        let error = prepare(json!([long_rule(1_126_000, 1_111_000)])).unwrap_err();
        assert!(error.to_string().contains("at most 300000 ms"), "{error}");
        assert!(error.to_string().contains("at most 1800000 ms"), "{error}");
        for (public, fetch) in [(1_200_001, 1_111_000), (1_800_000, 1_795_000)] {
            let error = with_limit(json!(1_200_000), public, fetch).unwrap_err();
            assert!(error.to_string().contains("at most 1200000 ms"), "{error}");
        }
        // The hard maximum, for the setting and for a rule.
        let config = with_limit(json!(1_800_000), 1_800_000, 1_795_000).unwrap();
        assert_eq!(ceiling_ms(&config), 1_800_000);
        let error = with_limit(json!(1_800_000), 1_800_001, 1_795_000).unwrap_err();
        assert!(error.to_string().contains("at most 1800000 ms"), "{error}");
        assert!(!error.to_string().contains("can raise this"), "{error}");
        for limit in [json!(0), json!(299_999), json!(1_800_001), json!(u64::MAX)] {
            let error = with_limit(limit.clone(), 300_000, 295_000).unwrap_err();
            assert!(
                error.to_string().contains("between 300000 and 1800000 ms"),
                "{limit}: {error}"
            );
        }
        // The setting alone changes no timeout and lifts no ordinary limit.
        let alone = prepare_with(json!([]), json!({"maxOperationDeadlineMs": 1_800_000})).unwrap();
        assert_eq!(ceiling_ms(&alone), 60_000);
        for ordinary in ["publicRequestTimeoutMs", "subgraphRequestTimeoutMs"] {
            let mut settings = json!({"maxOperationDeadlineMs": 1_800_000});
            settings[ordinary] = json!(300_001);
            assert!(prepare_with(json!([]), settings).is_err(), "{ordinary}");
        }
    }

    #[test]
    fn long_operations_run_to_their_configured_limits_and_no_further() {
        for (public, fetch) in [(390_000, 361_000), (1_800_000, 1_795_000)] {
            runs_to_its_limits(public, fetch);
        }
    }

    fn runs_to_its_limits(public: u64, fetch: u64) {
        let config = prepare_with(
            json!([long_rule(public, fetch)]),
            json!({"maxOperationDeadlineMs": public}),
        )
        .unwrap();
        let rule = config.operation_deadlines[0].clone();
        paused(async {
            // One fetch, just inside its limit and just past it.
            let started = Instant::now();
            assert!(fetch_after(&rule, started, fetch - 1).await.is_ok());
            let started = Instant::now();
            let result = fetch_after(&rule, started, fetch + 1).await;
            assert!(matches!(
                result,
                Err(SubgraphExecutorError::RequestTimeout(_))
            ));
            assert_eq!(started.elapsed(), Duration::from_millis(fetch));

            // A later fetch in the same request must leave the return time.
            let started = Instant::now();
            assert!(fetch_after(&rule, started, 200_000).await.is_ok());
            let result = fetch_after(&rule, started, public - 5_000 - 200_000 + 1).await;
            assert!(matches!(
                result,
                Err(SubgraphExecutorError::RequestTimeout(_))
            ));
            assert_eq!(started.elapsed(), Duration::from_millis(public - 5_000));
        });
        for (approved, handler_ms, ends_ms, answered) in [
            (true, public - 1, public - 1, true),
            (true, public + 1, public, false),
            (false, public - 1, 60_000, false),
        ] {
            paused(async {
                let started = Instant::now();
                let clock = RequestClock {
                    rules: config.operation_deadlines.clone().into(),
                    started,
                    ordinary_end: started + config.public_request_timeout,
                    candidate: OnceLock::new(),
                    active: OnceLock::new(),
                };
                let handler = async {
                    if approved {
                        clock.active.set(0).unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(handler_ms)).await;
                };
                let result = clock
                    .run(&RouterMetrics::default(), ResponseMode::default(), handler)
                    .await;
                assert_eq!(result.is_ok(), answered, "{approved} {handler_ms}");
                assert_eq!(started.elapsed(), Duration::from_millis(ends_ms));
            });
        }
    }

    fn prepare(rules: Value) -> Result<RouterConfig, RouterError> {
        prepare_with(rules, json!({}))
    }

    fn prepare_with(rules: Value, settings: Value) -> Result<RouterConfig, RouterError> {
        let mut file = json!({
            "listener":"127.0.0.1:4000",
            "anonymousDevelopment": true,
            "subgraphs":[{"name":"products", "graphqlUrl":"http://127.0.0.1:4100/graphql", "sdlUrl":"http://127.0.0.1:4100/sdl"}],
            "operationDeadlines":rules
        });
        file.as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        RouterFileConfig::from_json(&file.to_string())?
            .into_router_config()?
            .validate()
    }

    #[test]
    fn file_config_validates_scope_and_transport_room_before_startup() {
        let rule = json!({
            "documentSha256": "a".repeat(64),
            "operationName":"Read_2",
            "subgraphs":["products"],
            "publicRequestTimeoutMs":300000,
            "subgraphRequestTimeoutMs":295000,
            "returnTransportMs":5000
        });
        let config = prepare(json!([rule])).unwrap();
        assert_eq!(ceiling_ms(&config), 300000);
        assert_eq!(config.public_request_timeout, Duration::from_secs(60));
        assert_eq!(config.subgraph_request_timeout, Duration::from_secs(30));
        for (key, invalid) in [
            ("operationName", json!("")),
            ("operationName", json!("1Read")),
            ("operationName", json!("Read More")),
            ("documentSha256", json!("a".repeat(63))),
            ("documentSha256", json!("A".repeat(64))),
            ("documentSha256", json!("g".repeat(64))),
            ("subgraphs", json!([])),
            ("subgraphs", json!(["products", "products"])),
            ("subgraphs", json!(["unknown"])),
            ("publicRequestTimeoutMs", json!(300001)),
            ("publicRequestTimeoutMs", json!(299999)),
            ("subgraphRequestTimeoutMs", json!(29999)),
            ("subgraphRequestTimeoutMs", json!(300001)),
            ("subgraphRequestTimeoutMs", json!(0)),
            ("returnTransportMs", json!(0)),
            ("returnTransportMs", json!(u64::MAX)),
            ("unknown", json!(true)),
        ] {
            let mut bad = rule.clone();
            bad[key] = invalid;
            assert!(prepare(json!([bad])).is_err(), "{bad}");
        }
        assert!(prepare(json!([rule, rule])).is_err());
        let ordinary = prepare(json!([])).unwrap();
        assert_eq!(ceiling_ms(&ordinary), 60000);
        let short =
            OperationDeadline::new("a".repeat(64), "Read", ["products"], 59999, 30000, 1000);
        assert!(ordinary.with_operation_deadline(short).validate().is_err());
    }
}
