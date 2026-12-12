//! The pinned Hive adapter reports both executor overflow and broadcast lag via
//! synchronous OTel counters. Observe those calls, independently of exporters.
//!
//! When Hive runs the loss site inside its `REQUEST_IDENTIFIERS` task scope
//! (client WebSocket broadcast lag and HTTP SSE / multipart subgraph buffer
//! drainers), attribute the loss directly to the registered subscription
//! operation bound to that request so sibling operations and unrelated
//! subscribers' WebSockets remain open and the global admission gate is not
//! tripped.
//!
//! When a loss arrives outside any bound `REQUEST_IDENTIFIERS` scope (such as
//! Hive 0.3.27's WebSocket-subgraph executor drainer, which omits
//! `RequestTaskScope`), fail closed by invalidating active subscriptions on the
//! runtime and coalescing sustained unattributed losses until one second of
//! quiet. Never invalidate one-shot queries or mutations.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use hive_router::{
    telemetry::{
        TelemetryContext,
        logging::request_id::{REQUEST_IDENTIFIERS, RequestIdentifiers},
        metrics::{Metrics, catalog::names, subscription_metrics::SubscriptionMetrics},
    },
    tokio::sync::watch,
};
use opentelemetry::{
    KeyValue,
    metrics::{
        Counter, InstrumentBuilder, InstrumentProvider, Meter, SyncInstrument, UpDownCounter,
    },
};

/// Process-unique identifier for one active subscription operation tracked by
/// [`Continuity`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ContinuityOperationId(u64);

impl ContinuityOperationId {
    pub(crate) const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }
}

/// RAII registration for one active subscription operation's operation-scoped
/// Hive loss tracking.
pub(crate) struct OperationContinuityHandle {
    id: ContinuityOperationId,
    lost: Arc<AtomicBool>,
    continuity: Continuity,
}

impl OperationContinuityHandle {
    pub(crate) const fn id(&self) -> ContinuityOperationId {
        self.id
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}

impl Drop for OperationContinuityHandle {
    fn drop(&mut self) {
        self.continuity.unregister_operation(self.id);
    }
}

#[derive(Default)]
struct ScopedOperations {
    operations: HashMap<ContinuityOperationId, RegisteredOperation>,
    by_request: HashMap<usize, BoundRequest>,
}

struct RegisteredOperation {
    lost: Arc<AtomicBool>,
    local_loss: watch::Sender<u64>,
    bound_request_key: Option<usize>,
}

struct BoundRequest {
    request: Weak<RequestIdentifiers>,
    target: RequestTarget,
}

enum RequestTarget {
    Active(ContinuityOperationId),
    /// Retained as a weak tombstone until Hive's drainer and broadcast tasks
    /// release their `Arc<RequestIdentifiers>`, so trailing drops from an
    /// already-terminated burst never fall through to the runtime-wide fallback.
    Retired,
}

impl ScopedOperations {
    fn prune_dead_requests(&mut self) {
        self.by_request
            .retain(|_, bound| bound.request.strong_count() > 0);
    }
}

#[derive(Clone)]
pub(crate) struct Continuity {
    epochs: watch::Sender<u64>,
    last_loss: Arc<Mutex<Option<Instant>>>,
    next_operation_id: Arc<AtomicU64>,
    scoped: Arc<Mutex<ScopedOperations>>,
}

impl std::fmt::Debug for Continuity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Continuity")
            .field("epoch", &self.epoch())
            .finish()
    }
}

const LOSS_QUIET_PERIOD: Duration = Duration::from_secs(1);

impl Default for Continuity {
    fn default() -> Self {
        Self {
            epochs: watch::channel(0).0,
            last_loss: Default::default(),
            next_operation_id: Arc::new(AtomicU64::new(1)),
            scoped: Default::default(),
        }
    }
}

impl Continuity {
    pub(crate) fn register_operation(
        &self,
        local_loss: watch::Sender<u64>,
    ) -> OperationContinuityHandle {
        let id = loop {
            let candidate = self.next_operation_id.fetch_add(1, Ordering::Relaxed);
            if let Some(id) = ContinuityOperationId::from_raw(candidate) {
                break id;
            }
        };
        let lost = Arc::new(AtomicBool::new(false));
        let mut scoped = self
            .scoped
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        scoped.prune_dead_requests();
        scoped.operations.insert(
            id,
            RegisteredOperation {
                lost: lost.clone(),
                local_loss,
                bound_request_key: None,
            },
        );
        OperationContinuityHandle {
            id,
            lost,
            continuity: self.clone(),
        }
    }

    pub(crate) fn bind_request(
        &self,
        identifiers: &Arc<RequestIdentifiers>,
        id: ContinuityOperationId,
    ) {
        let key = Arc::as_ptr(identifiers) as usize;
        let weak = Arc::downgrade(identifiers);
        let mut scoped = self
            .scoped
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        scoped.prune_dead_requests();
        let target = if let Some(operation) = scoped.operations.get_mut(&id) {
            if let Some(previous_key) = operation.bound_request_key.replace(key)
                && previous_key != key
                && let Some(previous) = scoped.by_request.get_mut(&previous_key)
                && matches!(previous.target, RequestTarget::Active(bound_id) if bound_id == id)
            {
                previous.target = RequestTarget::Retired;
            }
            RequestTarget::Active(id)
        } else {
            RequestTarget::Retired
        };
        scoped.by_request.insert(
            key,
            BoundRequest {
                request: weak,
                target,
            },
        );
    }

    fn unregister_operation(&self, id: ContinuityOperationId) {
        let mut scoped = self
            .scoped
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(operation) = scoped.operations.remove(&id)
            && let Some(key) = operation.bound_request_key
            && let Some(bound) = scoped.by_request.get_mut(&key)
            && matches!(bound.target, RequestTarget::Active(bound_id) if bound_id == id)
        {
            if bound.request.strong_count() == 0 {
                scoped.by_request.remove(&key);
            } else {
                bound.target = RequestTarget::Retired;
            }
        }
        scoped.prune_dead_requests();
    }

    pub(crate) fn is_request_bound(&self, identifiers: &Arc<RequestIdentifiers>) -> bool {
        let key = Arc::as_ptr(identifiers) as usize;
        let scoped = self
            .scoped
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        scoped.by_request.get(&key).is_some_and(|bound| {
            bound
                .request
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, identifiers))
        })
    }

    pub(crate) fn lose_bound_request(&self, identifiers: &Arc<RequestIdentifiers>) -> bool {
        let key = Arc::as_ptr(identifiers) as usize;
        let wake = {
            let mut scoped = self
                .scoped
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let Some(bound) = scoped.by_request.get_mut(&key) else {
                return false;
            };
            let matches_live = bound
                .request
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, identifiers));
            if !matches_live {
                scoped.by_request.remove(&key);
                return false;
            }
            match bound.target {
                RequestTarget::Active(id) => {
                    bound.target = RequestTarget::Retired;
                    scoped.operations.get(&id).map(|operation| {
                        operation.lost.store(true, Ordering::Release);
                        operation.local_loss.clone()
                    })
                }
                RequestTarget::Retired => return true,
            }
        };
        if let Some(local_loss) = wake {
            local_loss.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
        true
    }

    pub(crate) fn lost(&self) {
        self.lost_at(Instant::now());
    }
    fn lost_at(&self, now: Instant) {
        let mut last = self
            .last_loss
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if last.is_none_or(|previous| now.saturating_duration_since(previous) >= LOSS_QUIET_PERIOD)
        {
            self.epochs
                .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
        // Concurrent callers may acquire the mutex in a different order from
        // when they sampled the clock. Never shorten the quiet interval.
        *last = Some(last.map_or(now, |previous| previous.max(now)));
    }
    pub(crate) fn subscription_epoch(&self) -> Option<u64> {
        let last = self
            .last_loss
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if last.is_some_and(|last| last.elapsed() < LOSS_QUIET_PERIOD) {
            None
        } else {
            Some(self.epoch())
        }
    }
    pub(crate) fn epoch(&self) -> u64 {
        *self.epochs.borrow()
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.epochs.subscribe()
    }
    pub(crate) fn install(&self, context: &mut TelemetryContext) {
        let meter = Meter::new(Arc::new(LossInstruments {
            continuity: self.clone(),
            delegate: context.meter().cloned(),
        }));
        let mut metrics = Metrics::new(context.meter());
        metrics.subscriptions = SubscriptionMetrics::new(Some(&meter));
        context.metrics = Arc::new(metrics);
    }
}

struct LossInstruments {
    continuity: Continuity,
    delegate: Option<Meter>,
}
impl InstrumentProvider for LossInstruments {
    fn u64_counter(&self, builder: InstrumentBuilder<'_, Counter<u64>>) -> Counter<u64> {
        let loss = matches!(
            builder.name.as_ref(),
            names::SUBSCRIPTIONS_SUBGRAPHS_DROPPED_MESSAGES_TOTAL
                | names::SUBSCRIPTIONS_CLIENTS_LAGGED_MESSAGES_TOTAL
        );
        let builder_name_is_client_lag =
            builder.name.as_ref() == names::SUBSCRIPTIONS_CLIENTS_LAGGED_MESSAGES_TOTAL;
        let delegate = self.delegate.as_ref().map(|meter| {
            let mut counter = meter.u64_counter(builder.name);
            if let Some(description) = builder.description {
                counter = counter.with_description(description);
            }
            if let Some(unit) = builder.unit {
                counter = counter.with_unit(unit);
            }
            counter.build()
        });
        Counter::new(Arc::new(LossCounter {
            continuity: loss.then(|| self.continuity.clone()),
            client_lag: builder_name_is_client_lag,
            delegate,
        }))
    }
    fn i64_up_down_counter(
        &self,
        builder: InstrumentBuilder<'_, UpDownCounter<i64>>,
    ) -> UpDownCounter<i64> {
        let meter = self
            .delegate
            .clone()
            .unwrap_or_else(|| Meter::new(Arc::new(NoMetrics)));
        let mut counter = meter.i64_up_down_counter(builder.name);
        if let Some(description) = builder.description {
            counter = counter.with_description(description);
        }
        if let Some(unit) = builder.unit {
            counter = counter.with_unit(unit);
        }
        counter.build()
    }
}
struct NoMetrics;
impl InstrumentProvider for NoMetrics {}
struct LossCounter {
    client_lag: bool,
    continuity: Option<Continuity>,
    delegate: Option<Counter<u64>>,
}
impl SyncInstrument<u64> for LossCounter {
    fn measure(&self, value: u64, attributes: &[KeyValue]) {
        // HTTP receiver lag cannot skip frames for a WebSocket receiver.
        let relevant = !self.client_lag
            || attributes.iter().any(|attribute| {
                attribute.key.as_str() == "subscription.transport"
                    && attribute.value.as_str() == "websocket"
            });
        if relevant
            && value != 0
            && let Some(continuity) = &self.continuity
        {
            let attributed = REQUEST_IDENTIFIERS
                .try_with(Arc::clone)
                .ok()
                .is_some_and(|identifiers| continuity.lose_bound_request(&identifiers));
            if !attributed {
                continuity.lost();
            }
        }
        if let Some(delegate) = &self.delegate {
            delegate.add(value, attributes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_router::{
        executor::executors::subscription_buffer::{SendOutcome, try_send_or_drop},
        telemetry::metrics::subscription_metrics::SubscriptionTransport,
    };

    #[test]
    fn http_client_lag_does_not_invalidate_websocket_subscribers() {
        let continuity = Continuity::default();
        let mut context =
            TelemetryContext::from_propagation_config(&Default::default(), &Default::default());
        continuity.install(&mut context);
        context
            .metrics
            .subscriptions
            .record_client_lag(SubscriptionTransport::HttpSse, 3);
        assert_eq!(continuity.epoch(), 0);
        context
            .metrics
            .subscriptions
            .record_client_lag(SubscriptionTransport::WebSocket, 3);
        assert_eq!(continuity.epoch(), 1);
    }

    #[test]
    fn pinned_executor_overflow_and_broadcast_lag_signal_without_exporters() {
        let continuity = Continuity::default();
        let mut context =
            TelemetryContext::from_propagation_config(&Default::default(), &Default::default());
        continuity.install(&mut context);
        let (tx, _rx) = hive_router::tokio::sync::mpsc::channel(1);
        assert!(matches!(
            try_send_or_drop(
                &tx,
                (),
                &context,
                SubscriptionTransport::HttpSse,
                "secret-subgraph",
                "secret-url"
            ),
            SendOutcome::Sent
        ));
        assert_eq!(continuity.epoch(), 0);
        assert!(matches!(
            try_send_or_drop(
                &tx,
                (),
                &context,
                SubscriptionTransport::HttpSse,
                "secret-subgraph",
                "secret-url"
            ),
            SendOutcome::Dropped
        ));
        assert_eq!(continuity.epoch(), 1);
        context
            .metrics
            .subscriptions
            .record_client_lag(SubscriptionTransport::WebSocket, 7);
        assert_eq!(continuity.epoch(), 1);
        context
            .metrics
            .subscriptions
            .record_client_sent(SubscriptionTransport::WebSocket);
        assert_eq!(continuity.epoch(), 1);
    }

    #[test]
    fn operation_scoped_hive_loss_spares_siblings_other_connections_and_admission() {
        use hive_router::telemetry::logging::request_id::{
            RequestIdentifierExtractor, WithRequestIdentifiers,
        };

        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let continuity = Continuity::default();
            let mut context =
                TelemetryContext::from_propagation_config(&Default::default(), &Default::default());
            continuity.install(&mut context);

            let (affected_tx, affected_rx) = watch::channel(0_u64);
            let (other_tx, other_rx) = watch::channel(0_u64);
            let affected_op = continuity.register_operation(affected_tx.clone());
            let sibling_op = continuity.register_operation(affected_tx);
            let other_op = continuity.register_operation(other_tx);

            let extractor = RequestIdentifierExtractor::default();
            let headers = hive_router::http::HeaderMap::new();
            let otel = opentelemetry::Context::new();
            let affected_ids = Arc::new(extractor.extract(&headers, &otel));
            let sibling_ids = Arc::new(extractor.extract(&headers, &otel));
            let other_ids = Arc::new(extractor.extract(&headers, &otel));

            continuity.bind_request(&affected_ids, affected_op.id());
            continuity.bind_request(&sibling_ids, sibling_op.id());
            continuity.bind_request(&other_ids, other_op.id());

            // Simulate executor drop-on-full inside the affected operation's
            // RequestTaskScope.
            async {
                let (tx, _rx) = hive_router::tokio::sync::mpsc::channel(1);
                assert!(matches!(
                    try_send_or_drop(
                        &tx,
                        (),
                        &context,
                        SubscriptionTransport::HttpSse,
                        "products",
                        "http://products.test/graphql"
                    ),
                    SendOutcome::Sent
                ));
                assert!(matches!(
                    try_send_or_drop(
                        &tx,
                        (),
                        &context,
                        SubscriptionTransport::HttpSse,
                        "products",
                        "http://products.test/graphql"
                    ),
                    SendOutcome::Dropped
                ));
            }
            .with_request_id(affected_ids.clone())
            .await;

            assert!(
                affected_op.is_lost(),
                "affected operation must be marked lost"
            );
            assert!(
                !sibling_op.is_lost(),
                "sibling operation on the same connection must stay unaffected"
            );
            assert!(
                !other_op.is_lost(),
                "other subscriber's operation must stay unaffected"
            );
            assert_eq!(*affected_rx.borrow(), 1);
            assert_eq!(*other_rx.borrow(), 0);
            assert_eq!(
                continuity.epoch(),
                0,
                "attributed loss must not bump the runtime-wide epoch"
            );
            assert_eq!(
                continuity.subscription_epoch(),
                Some(0),
                "attributed loss must not close the global admission gate"
            );

            // Drop the affected handle (as the connection does when it sends
            // SUBSCRIPTION_CONTINUITY_LOST) while Hive's drainer task still
            // holds `affected_ids`, then emit trailing drops. The retired
            // tombstone must absorb them without falling back globally.
            drop(affected_op);
            async {
                context
                    .metrics
                    .subscriptions
                    .record_client_lag(SubscriptionTransport::WebSocket, 5);
            }
            .with_request_id(affected_ids.clone())
            .await;

            assert!(!sibling_op.is_lost());
            assert!(!other_op.is_lost());
            assert_eq!(continuity.epoch(), 0);
            assert_eq!(continuity.subscription_epoch(), Some(0));

            // Simulate WebSocket broadcast lag inside `other_op`'s scope.
            async {
                context
                    .metrics
                    .subscriptions
                    .record_client_lag(SubscriptionTransport::WebSocket, 3);
            }
            .with_request_id(other_ids)
            .await;

            assert!(other_op.is_lost());
            assert!(!sibling_op.is_lost());
            assert_eq!(*other_rx.borrow(), 1);
            assert_eq!(continuity.epoch(), 0);
            assert_eq!(continuity.subscription_epoch(), Some(0));

            // Once Hive drops the dead request scope, pruning clears the
            // retired tombstone.
            drop(affected_ids);
            drop(sibling_op);
            drop(other_op);
            drop(sibling_ids);
            let _probe = continuity.register_operation(watch::channel(0).0);
            assert!(
                continuity.scoped.lock().unwrap().by_request.is_empty(),
                "dead request tombstones must be pruned"
            );
        });
    }
}

#[cfg(test)]
mod debounce_tests {
    use super::*;
    #[test]
    fn sustained_loss_is_coalesced_until_a_full_quiet_period() {
        let continuity = Continuity::default();
        let now = Instant::now();
        continuity.lost_at(now);
        for offset in 1..1000 {
            continuity.lost_at(now + Duration::from_millis(offset));
        }
        assert_eq!(continuity.epoch(), 1);
        assert!(continuity.subscription_epoch().is_none());
        // Admission reopens only after quiet, retaining the epoch so operations
        // that predate the loss cannot be mistaken for new streams.
        *continuity.last_loss.lock().unwrap() = Some(now - Duration::from_secs(2));
        assert_eq!(continuity.subscription_epoch(), Some(1));
        continuity.lost_at(now + Duration::from_secs(2));
        assert_eq!(continuity.epoch(), 2);
    }
}
