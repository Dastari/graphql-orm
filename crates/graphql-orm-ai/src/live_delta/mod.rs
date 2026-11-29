//! Bounded, UTF-8-safe coalescing for trusted live provider text delivery.

use std::time::Instant;

use async_trait::async_trait;

use crate::{
    AiBudgetReservationId, AiError, AiRunId, AiRunLease, AiScope, AiSessionId, ProviderKind,
};

mod coalescer;

/// Model-visible live delta class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AiLiveDeltaKind {
    /// Visible assistant text.
    Text,
    /// Provider-supported visible reasoning summary, never hidden reasoning.
    ReasoningSummary,
}

/// Deployment hard bounds for live provider delta batching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiLiveDeltaCoalescerLimits {
    maximum_delay: std::time::Duration,
    maximum_bytes: usize,
}

impl AiLiveDeltaCoalescerLimits {
    /// Creates bounds no weaker than the runtime's 50 ms / 4 KiB contract.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the delay is in
    /// `1 ms..=50 ms` and the byte ceiling is in `4..=4096`. Four bytes ensures
    /// any one valid Unicode scalar can be emitted without splitting UTF-8.
    pub fn new(maximum_delay: std::time::Duration, maximum_bytes: usize) -> Result<Self, AiError> {
        if maximum_delay < std::time::Duration::from_millis(1)
            || maximum_delay > std::time::Duration::from_millis(50)
            || !(4..=4_096).contains(&maximum_bytes)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid live-delta coalescer limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_delay,
            maximum_bytes,
        })
    }

    /// Maximum time a non-empty batch may remain buffered.
    pub const fn maximum_delay(&self) -> std::time::Duration {
        self.maximum_delay
    }

    /// Maximum UTF-8 byte length of any emitted batch.
    pub const fn maximum_bytes(&self) -> usize {
        self.maximum_bytes
    }
}

impl Default for AiLiveDeltaCoalescerLimits {
    fn default() -> Self {
        Self {
            maximum_delay: std::time::Duration::from_millis(50),
            maximum_bytes: 4_096,
        }
    }
}

/// One bounded model-visible live batch.
///
/// Text remains sensitive application content. A trusted backend sink must
/// bind it to the current run fence, apply the scope content-protection policy,
/// and persist it before emitting a durable cursor event. This value by itself
/// is neither durable nor authorized for external disclosure.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "live delta batches must be persisted/delivered or explicitly discarded"]
pub struct AiLiveDeltaBatch {
    sequence: u64,
    kind: AiLiveDeltaKind,
    text: String,
}

impl AiLiveDeltaBatch {
    /// Monotonic batch order within this coalescer instance.
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Visible content class.
    pub const fn kind(&self) -> AiLiveDeltaKind {
        self.kind
    }

    /// Bounded UTF-8 content.
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Exact server-owned binding for one provisional provider-visible batch.
///
/// The context binds a batch to the current session/run attempt, settled
/// provider route selection, uncertain budget reservation, scope, and audit
/// correlation. It proves no current access, content protection, durable
/// persistence, or client disclosure by itself; an [`AiLiveDeltaSink`] must
/// recheck those properties for every batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiLiveDeltaPersistenceContext {
    session_id: AiSessionId,
    run_id: AiRunId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
    scope: AiScope,
    correlation_id: String,
    provider_kind: ProviderKind,
    provider_model: String,
    provider_response_id: Option<String>,
    budget_reservation_id: AiBudgetReservationId,
}

impl AiLiveDeltaPersistenceContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        lease: &AiRunLease,
        scope: AiScope,
        correlation_id: String,
        provider_kind: ProviderKind,
        provider_model: String,
        provider_response_id: Option<String>,
        budget_reservation_id: AiBudgetReservationId,
    ) -> Self {
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            scope,
            correlation_id,
            provider_kind,
            provider_model,
            provider_response_id,
            budget_reservation_id,
        }
    }

    /// Session receiving the protected durable event.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Run producing the provisional content.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Exact provider-call attempt.
    pub const fn attempt_id(&self) -> uuid::Uuid {
        self.attempt_id
    }

    /// Exact durable fencing generation.
    pub const fn lease_generation(&self) -> i64 {
        self.lease_generation
    }

    /// Application-defined access and protection scope.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Server-owned correlation identifier.
    pub fn correlation_id(&self) -> &str {
        &self.correlation_id
    }

    /// Provider family selected by the host plan.
    pub const fn provider_kind(&self) -> &ProviderKind {
        &self.provider_kind
    }

    /// Exact selected provider model.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Provider response reference observed before this batch, when available.
    pub fn provider_response_id(&self) -> Option<&str> {
        self.provider_response_id.as_deref()
    }

    /// Atomic budget reservation currently marked uncertain for this turn.
    pub const fn budget_reservation_id(&self) -> AiBudgetReservationId {
        self.budget_reservation_id
    }
}

/// Protected durable persistence boundary for provisional visible provider
/// batches.
///
/// Implementations must rehydrate current authority, verify the live run fence
/// and uncertain provider budget, protect the batch, and commit its durable
/// cursor event before returning. They must never persist tool arguments,
/// hidden reasoning, raw provider frames, or unbounded content.
#[async_trait]
pub trait AiLiveDeltaSink: Send + Sync {
    /// Persists one exact ordered visible batch.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing, current access/protection
    /// denial, mismatched provider/budget binding, malformed content, or a
    /// persistence failure. An error occurs after provider transport began and
    /// therefore must not cause automatic provider replay.
    async fn persist_batch(
        &self,
        lease: &AiRunLease,
        context: &AiLiveDeltaPersistenceContext,
        batch: &AiLiveDeltaBatch,
    ) -> Result<(), AiError>;
}

struct PendingDelta {
    text: String,
    started_at: Instant,
    first_fragment_order: u64,
}

/// In-memory batching state for one provider turn.
///
/// Call [`Self::flush_due`] from a timer no later than
/// [`AiLiveDeltaCoalescerLimits::maximum_delay`], even when the provider stream
/// is idle. Call [`Self::flush_all`] before final output persistence. The
/// coalescer is deliberately synchronous and performs no I/O, locking, task
/// spawning, authorization, persistence, or delivery.
pub struct AiLiveDeltaCoalescer {
    limits: AiLiveDeltaCoalescerLimits,
    text: Option<PendingDelta>,
    reasoning_summary: Option<PendingDelta>,
    next_fragment_order: u64,
    next_batch_sequence: u64,
}

#[cfg(test)]
#[path = "../../tests/live_delta/unit.rs"]
mod tests;
