//! Share admission with private exchanges without restarting Hive's HTTP timeout.
use std::{
    sync::{Arc, OnceLock},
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
    tokio::{
        sync::Semaphore,
        time::{self, timeout_at},
    },
};

use super::{ContinuationError, ContinuationPage};
use crate::metrics::RouterMetrics;

pub(super) fn remaining(deadline: time::Instant) -> Result<Duration, ContinuationError> {
    deadline
        .checked_duration_since(time::Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or(ContinuationError)
}

pub(super) async fn private_exchange(
    slots: Option<&Semaphore>,
    deadline: time::Instant,
    page: &OnceLock<ContinuationPage>,
    fetch: impl Future<Output = Result<(ContinuationPage, String), ContinuationError>>,
) -> Result<String, ContinuationError> {
    timeout_at(deadline, async {
        let _permit = slots
            .ok_or(ContinuationError)?
            .acquire()
            .await
            .map_err(|_| ContinuationError)?;
        // Tokio polls the inner future first, even if the permit or body
        // became ready while this task was parked past the deadline.
        let mut fetch = std::pin::pin!(fetch);
        let (verified, body) = std::future::poll_fn(|cx| {
            remaining(deadline)?;
            fetch.as_mut().poll(cx)
        })
        .await?;
        // A single poll can also run past the deadline during verification.
        remaining(deadline)?;
        page.set(verified).map_err(|_| ContinuationError)?;
        Ok(body)
    })
    .await
    .unwrap_or(Err(ContinuationError))
}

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

        // Hive starts its transport timer after the HTTP hook. Racing it
        // with another timer can skip connection retirement and error
        // telemetry. Caller cancellation still drops the fetch and permit.
        let fetch = self.inner.execute(request, Some(remaining), state);
        ADMISSION_STARTED.scope(started, fetch).await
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

#[cfg(test)]
mod tests {
    use super::*;
    use hive_router::tokio::runtime;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn paused(test: impl Future<Output = ()>) {
        runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(test);
    }

    #[test]
    fn expired_private_waiter_never_dispatches() {
        paused(async {
            let slots = Semaphore::new(1);
            let held = slots.try_acquire().unwrap();
            let page = OnceLock::new();
            let deadline = time::Instant::now() + Duration::from_secs(1);
            let request = private_exchange(Some(&slots), deadline, &page, async {
                panic!("dispatched after admission expired")
            });
            let mut request = std::pin::pin!(request);
            assert!(futures::poll!(&mut request).is_pending());
            drop(held);
            time::advance(Duration::from_secs(2)).await;
            assert!(request.await.is_err());
            assert!(page.get().is_none());
            assert!(slots.try_acquire().is_ok());
        });
    }

    #[test]
    fn late_private_body_cannot_publish_a_revision() {
        paused(async {
            let slots = Semaphore::new(1);
            let held = slots.try_acquire().unwrap();
            let page = OnceLock::new();
            let deadline = time::Instant::now() + Duration::from_secs(1);
            let (send, body) = futures::channel::oneshot::channel();
            let request = private_exchange(Some(&slots), deadline, &page, async {
                body.await.unwrap();
                assert!(time::Instant::now() < deadline, "polled a late body");
                Ok(verified_page())
            });
            let mut request = std::pin::pin!(request);
            assert!(futures::poll!(&mut request).is_pending());
            time::advance(Duration::from_millis(700)).await;
            drop(held);
            assert!(futures::poll!(&mut request).is_pending());
            assert!(slots.try_acquire().is_err());
            assert_eq!(remaining(deadline).unwrap(), Duration::from_millis(300));
            send.send(()).unwrap();
            time::advance(Duration::from_millis(400)).await;
            assert!(request.await.is_err());
            assert!(page.get().is_none());
            assert!(slots.try_acquire().is_ok());
        });
    }

    fn verified_page() -> (ContinuationPage, String) {
        let response = serde_json::json!({"data":{"items":[]}});
        let body = response.to_string();
        (
            ContinuationPage {
                response,
                revision: [1; 32],
            },
            body,
        )
    }

    #[test]
    fn verification_reaching_the_deadline_cannot_publish_a_revision() {
        paused(async {
            let slots = Semaphore::new(1);
            let page = OnceLock::new();
            let budget = Duration::from_secs(1);
            let deadline = time::Instant::now() + budget;
            let result = private_exchange(Some(&slots), deadline, &page, async {
                // Advance changes the clock before yielding. Poll it once
                // to model synchronous verification within this same poll.
                let _ = futures::poll!(std::pin::pin!(time::advance(budget)));
                assert_eq!(time::Instant::now(), deadline);
                Ok(verified_page())
            })
            .await;
            assert!(result.is_err());
            assert!(page.get().is_none());
            assert!(slots.try_acquire().is_ok());
        });
    }

    struct StalledTransport {
        handled: Arc<AtomicBool>,
    }

    #[hive_router::async_trait]
    impl SubgraphExecutor for StalledTransport {
        fn executor_name(&self) -> &str {
            "stalled"
        }
        fn endpoint(&self) -> &Uri {
            unreachable!()
        }

        async fn execute<'a>(
            &self,
            _: SubgraphExecutionRequest<'a>,
            timeout: Option<Duration>,
            _: Option<&'a PluginRequestState<'a>>,
        ) -> Result<SubgraphResponse<'static>, SubgraphExecutorError> {
            assert!(SharedExecutor::admission_started().is_some());
            // Like Hive, start the header timeout only after the HTTP hook.
            time::sleep(Duration::from_millis(50)).await;
            let elapsed = time::timeout(timeout.unwrap(), std::future::pending::<()>())
                .await
                .unwrap_err();
            self.handled.store(true, Ordering::SeqCst);
            Err(elapsed.into())
        }

        async fn subscribe<'a>(
            &self,
            _: SubgraphExecutionRequest<'a>,
            _: Option<Duration>,
        ) -> Result<
            BoxStream<'static, Result<SubgraphResponse<'static>, SubgraphExecutorError>>,
            SubgraphExecutorError,
        > {
            unreachable!()
        }
    }

    #[test]
    fn ordinary_transport_runs_its_own_timeout_cleanup() {
        paused(async {
            let slots = Arc::new(Semaphore::new(1));
            let handled = Arc::new(AtomicBool::new(false));
            let executor = SharedExecutor::wrap(
                StalledTransport {
                    handled: handled.clone(),
                }
                .to_boxed_arc(),
                slots.clone(),
                Duration::from_secs(1),
                Arc::default(),
            );
            let request = SubgraphExecutionRequest {
                query: "{ items }",
                document_name_write_pos: 0,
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
                is_query: true,
            };
            assert!(matches!(
                executor.execute(request, None, None).await,
                Err(SubgraphExecutorError::RequestTimeout(_))
            ));
            assert!(
                handled.load(Ordering::SeqCst),
                "transport dropped before cleanup"
            );
            assert!(slots.try_acquire().is_ok());
        });
    }
}
