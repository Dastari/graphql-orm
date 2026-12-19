//! Share admission with private exchanges without restarting Hive's HTTP timeout.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use futures::stream::BoxStream;
use hive_router::{
    executor::{
        executors::{
            common::{SubgraphExecutionRequest, SubgraphExecutor, SubgraphExecutorBoxedArc},
            error::SubgraphExecutorError,
        },
        response::subgraph_response::SubgraphResponse,
    },
    http::Uri,
    plugins::plugin_context::PluginRequestState,
    tokio::{sync::Semaphore, time::timeout_at},
};

use crate::metrics::RouterMetrics;

// Each fetch has its own queue time, even when several fetches share a
// PluginContext. Scope only the timestamp to the wrapped executor future.
hive_router::tokio::task_local! {
    static ADMISSION_STARTED: Instant;
}

pub(crate) struct SharedExecutor {
    inner: SubgraphExecutorBoxedArc,
    slots: Arc<Semaphore>,
    timeout: Duration,
    metrics: Arc<RouterMetrics>,
}

impl SharedExecutor {
    pub(crate) fn admission_started() -> Option<Instant> {
        ADMISSION_STARTED.try_with(|started| *started).ok()
    }

    pub(crate) fn wrap(
        inner: SubgraphExecutorBoxedArc,
        slots: Arc<Semaphore>,
        timeout: Duration,
        metrics: Arc<RouterMetrics>,
    ) -> SubgraphExecutorBoxedArc {
        Self {
            inner,
            slots,
            timeout,
            metrics,
        }
        .to_boxed_arc()
    }
}

#[hive_router::async_trait]
impl SubgraphExecutor for SharedExecutor {
    fn executor_name(&self) -> &str {
        self.inner.executor_name()
    }

    fn endpoint(&self) -> &Uri {
        self.inner.endpoint()
    }

    async fn execute<'a>(
        &self,
        request: SubgraphExecutionRequest<'a>,
        timeout: Option<Duration>,
        state: Option<&'a PluginRequestState<'a>>,
    ) -> Result<SubgraphResponse<'static>, SubgraphExecutorError> {
        self.metrics.subgraph_request();
        let started = Instant::now();
        let deadline = started + timeout.unwrap_or(self.timeout);
        let slot = timeout_at(deadline.into(), self.slots.acquire()).await;
        let remaining = deadline.saturating_duration_since(Instant::now());
        // Tokio can poll a ready permit before observing an expired timer.
        let _permit = match slot {
            Ok(Ok(permit)) if !remaining.is_zero() => permit,
            _ => {
                // This fetch never reaches the HTTP hook that normally records it.
                self.metrics.subgraph_response(
                    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                    false,
                );
                return Err(SubgraphExecutorError::RequestSlotTimeout);
            }
        };

        // Dropping this future also releases the permit during a body read.
        // Give Hive the remainder for its own transport timers and bound the
        // whole future so time in HTTP hooks also counts toward the deadline.
        let fetch = self.inner.execute(request, Some(remaining), state);
        timeout_at(deadline.into(), ADMISSION_STARTED.scope(started, fetch)).await?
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
