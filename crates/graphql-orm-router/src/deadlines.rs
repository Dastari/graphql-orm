//! Request-local HTTP deadlines. Hive's outer timeout is static. When rules
//! exist it remains a hard ceiling, with the ordinary timer enforced around
//! the same handler until the authorized plan qualifies for an extension.

use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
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
    tokio,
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
/// timeout and at most 300000 ms. The public budget must fit the fetch budget
/// plus a positive allowance for returning the response. Only one rule per
/// document and operation is allowed.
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

pub(crate) fn validate(config: &RouterConfig, names: &BTreeSet<String>) -> Result<(), RouterError> {
    let invalid =
        |message: &'static str| RouterError::new(RouterErrorKind::InvalidConfiguration, message);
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
        let public = rule.public_request_timeout_ms;
        let fetch = rule.subgraph_request_timeout_ms;
        if public > 300_000
            || fetch > 300_000
            || Duration::from_millis(public) < config.public_request_timeout
            || Duration::from_millis(fetch) < config.subgraph_request_timeout
            || rule.return_transport_ms == 0
            || public.saturating_sub(fetch) < rule.return_transport_ms
        {
            return Err(invalid(
                "operation deadlines must be at least the ordinary timeouts and at most 300000 ms, with positive return transport time after the fetch",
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
    ordinary: Duration,
    metrics: Arc<RouterMetrics>,
}

impl DeadlineLayer {
    pub(crate) fn new(config: &RouterConfig, metrics: Arc<RouterMetrics>) -> Self {
        Self {
            rules: config.operation_deadlines.clone().into(),
            ordinary: config.public_request_timeout,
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
    payload.executor = TimedFetch {
        inner: payload.executor.clone(),
        timeout: Duration::from_millis(rule.subgraph_request_timeout_ms),
        cutoff: clock.started
            + Duration::from_millis(rule.public_request_timeout_ms - rule.return_transport_ms),
    }
    .to_boxed_arc();
}

struct TimedFetch {
    inner: SubgraphExecutorBoxedArc,
    timeout: Duration,
    cutoff: Instant,
}

async fn execute_until<T>(
    end: tokio::time::Instant,
    fetch: impl Future<Output = T>,
) -> Result<T, tokio::time::error::Elapsed> {
    // Tokio polls the inner future before the timer, even on a late wake.
    // Check every poll so an expired slot waiter cannot proceed to dispatch.
    let mut fetch = std::pin::pin!(fetch);
    let guarded = std::future::poll_fn(|cx| {
        if tokio::time::Instant::now() >= end {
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
        execute_until(
            end.into(),
            self.inner.execute(request, Some(timeout), state),
        )
        .await?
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
        if self.layer.rules.is_empty() || matches!(req.path(), "/health" | "/readiness") {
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
            ordinary_end: started + self.layer.ordinary,
            candidate: OnceLock::new(),
            active: OnceLock::new(),
        });
        if let Some(context) = context {
            context.insert(clock.clone());
        }
        let mode = request.negotiate(false).unwrap_or_default();
        let req = WebRequest::from_parts(request, body, state);
        let mut handler = std::pin::pin!(ctx.call(&self.service, req));
        let mut end = clock.ordinary_end;
        loop {
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(end.into()) => {
                    if let Some(&index) = clock.active.get() {
                        let extended = clock.started + Duration::from_millis(clock.rules[index].public_request_timeout_ms);
                        if extended > end {
                            end = extended;
                            continue;
                        }
                    }
                    self.layer.metrics.graphql_error();
                    return Err(WebError::from_err(Expired(mode)));
                }
                result = &mut handler => return result,
            }
        }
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

    #[test]
    fn queued_mutation_cannot_dispatch_during_the_return_reserve() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let start = tokio::time::Instant::now();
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
                assert!(tokio::time::Instant::now() < public_end);
            });
    }

    fn prepare(rules: Value) -> Result<RouterConfig, RouterError> {
        let file = json!({
            "listener":"127.0.0.1:4000",
            "anonymousDevelopment": true,
            "subgraphs":[{"name":"products", "graphqlUrl":"http://127.0.0.1:4100/graphql", "sdlUrl":"http://127.0.0.1:4100/sdl"}],
            "operationDeadlines":rules
        });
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
