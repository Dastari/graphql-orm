use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[cfg(doc)]
use super::AiBudgetService;
use super::{AiBudgetAmounts, AiBudgetReservation};
use crate::{AiBudgetReservationId, AiHarnessDriverKind, AiHarnessInstanceId};

/// Final provider-call classification used for transactional reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiBudgetReconciliationOutcome {
    /// Actual usage is authoritative and unused capacity may be released.
    Commit,
    /// The provider was provably not called and the full reservation may be released.
    ReleaseUnused,
    /// External execution may have occurred; reserved capacity must remain held.
    MarkUncertain,
}

/// Exact once-only budget reconciliation request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiBudgetReconciliation {
    /// Reservation being reconciled.
    pub reservation_id: AiBudgetReservationId,
    /// Current attempt identifier.
    pub attempt_id: Uuid,
    /// Current fencing generation.
    pub lease_generation: i64,
    /// Authoritative actual usage when known.
    pub actual: Option<AiBudgetAmounts>,
    /// Provider-reported cached input tokens. Required for committed usage,
    /// absent for an unused release, and optional while an outcome is uncertain.
    pub cached_input_tokens: Option<u64>,
    /// Safe final classification.
    pub outcome: AiBudgetReconciliationOutcome,
}

/// Optional 5-channel token and harness-instance metadata recorded alongside a
/// committed budget reconciliation.
///
/// `cache_write_input_tokens` is a subset of `actual.input_tokens` disjoint
/// from `cached_input_tokens` (`cached_input_tokens + cache_write_input_tokens
/// <= actual.input_tokens`). `reasoning_output_tokens` is a subset of
/// `actual.output_tokens` (`reasoning_output_tokens <= actual.output_tokens`).
///
/// When `cache_savings_microunits` is `None`, [`crate::OrmAiBudgetService`]
/// derives integer cache savings from the exact immutable pricing policy
/// referenced by the budget reservation whenever that policy exists in the ORM
/// pricing catalog and evaluates cleanly; derivation errors degrade to `None`
/// and never abort the authoritative budget commit.
///
/// Built-in provider loops in `graphql-orm-ai` currently reconcile via
/// [`AiBudgetService::reconcile`], recording `0` for `cache_write_input_tokens`
/// and `reasoning_output_tokens` and `None` for harness attribution while still
/// deriving `cache_savings_microunits` when a pricing policy exists. Hosts
/// calling [`AiBudgetService::reconcile_with_usage_details`] directly populate
/// these fields atomically with the budget commit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiUsageRecordingDetails {
    /// Cache-creation / cache-write subset of total input tokens.
    pub cache_write_input_tokens: u64,
    /// Reasoning / thinking subset of total output tokens.
    pub reasoning_output_tokens: u64,
    /// Optional harness driver family responsible for this call.
    pub harness_kind: Option<AiHarnessDriverKind>,
    /// Optional isolated harness instance identifier responsible for this call.
    pub provider_instance_id: Option<AiHarnessInstanceId>,
    /// Optional explicit cache-savings microunits; `None` lets the ORM budget
    /// service derive it from the bound pricing policy when present.
    pub cache_savings_microunits: Option<u64>,
}

impl AiUsageRecordingDetails {
    /// Creates default zeroed recording details with no harness attribution.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the cache-creation / cache-write subset of total input tokens.
    #[must_use]
    pub const fn with_cache_write_input_tokens(mut self, tokens: u64) -> Self {
        self.cache_write_input_tokens = tokens;
        self
    }

    /// Sets the reasoning / thinking subset of total output tokens.
    #[must_use]
    pub const fn with_reasoning_output_tokens(mut self, tokens: u64) -> Self {
        self.reasoning_output_tokens = tokens;
        self
    }

    /// Sets the harness driver family responsible for this call.
    #[must_use]
    pub fn with_harness_kind(mut self, harness_kind: AiHarnessDriverKind) -> Self {
        self.harness_kind = Some(harness_kind);
        self
    }

    /// Sets the isolated harness instance identifier responsible for this call.
    #[must_use]
    pub fn with_provider_instance_id(mut self, provider_instance_id: AiHarnessInstanceId) -> Self {
        self.provider_instance_id = Some(provider_instance_id);
        self
    }

    /// Sets explicit cache-savings microunits instead of deriving them from the
    /// pricing catalog.
    #[must_use]
    pub const fn with_cache_savings_microunits(mut self, microunits: u64) -> Self {
        self.cache_savings_microunits = Some(microunits);
        self
    }
}

/// Durable result of an idempotent budget reconciliation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AiBudgetReconciliationResult {
    /// Reservation after the transaction committed.
    pub reservation: AiBudgetReservation,
    /// Capacity moved from reserved to committed counters.
    pub committed: AiBudgetAmounts,
    /// Proven unused capacity released from reserved counters.
    pub released: AiBudgetAmounts,
    /// Capacity still held because external execution is uncertain.
    pub held: AiBudgetAmounts,
}
