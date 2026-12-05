//! Atomic budget reservation contracts for provider execution.

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AiBudgetReservationId, AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiRunId, AiScope,
    AiSessionId, ModelReasoningEffort, ModelRequest, ProviderError, ProviderKind,
};

/// Token, cost, and unit capacity reserved or consumed by one provider call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiBudgetAmounts {
    /// Estimated or actual total input tokens.
    ///
    /// Provider-reported cached input is a subset recorded separately during
    /// reconciliation; it must not be added to this total.
    pub input_tokens: u64,
    /// Maximum or actual output tokens.
    pub output_tokens: u64,
    /// Provider/tool-specific billable units.
    pub tool_units: u64,
    /// Provider/image-specific billable units.
    pub image_units: u64,
    /// Cost in deployment-defined integer microunits.
    pub cost_microunits: u64,
    /// Run/call count consumed by the reservation.
    pub runs: u64,
}

impl AiBudgetAmounts {
    /// Returns whether this amount fits completely within the supplied ceiling.
    pub const fn fits_within(self, ceiling: Self) -> bool {
        self.input_tokens <= ceiling.input_tokens
            && self.output_tokens <= ceiling.output_tokens
            && self.tool_units <= ceiling.tool_units
            && self.image_units <= ceiling.image_units
            && self.cost_microunits <= ceiling.cost_microunits
            && self.runs <= ceiling.runs
    }
}

/// Durable state of an atomic provider budget reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiBudgetReservationState {
    /// Capacity is reserved and may authorize its exact provider call once.
    Reserved,
    /// Actual usage was committed and unused capacity released.
    Committed,
    /// No provider call occurred and all reserved capacity was released.
    Released,
    /// External execution is uncertain; capacity remains held for reconciliation.
    Uncertain,
    /// A provably unused reservation expired and was released.
    Expired,
}

impl AiBudgetReservationState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Committed => "committed",
            Self::Released => "released",
            Self::Uncertain => "uncertain",
            Self::Expired => "expired",
        }
    }

    pub(crate) fn from_persisted(value: &str) -> Option<Self> {
        [
            Self::Reserved,
            Self::Committed,
            Self::Released,
            Self::Uncertain,
            Self::Expired,
        ]
        .into_iter()
        .find(|state| state.as_str() == value)
    }
}

/// Request passed to the transactional budget service before provider egress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiBudgetReservationRequest {
    /// Session/application scope used to resolve applicable budget policies.
    pub scope: AiScope,
    /// Session owning the provider call.
    pub session_id: AiSessionId,
    /// Run owning the provider call.
    pub run_id: AiRunId,
    /// Current durable attempt identifier.
    pub attempt_id: Uuid,
    /// Current monotonically increasing run fencing generation.
    pub lease_generation: i64,
    /// Exact provider family.
    pub provider_kind: ProviderKind,
    /// Exact provider model.
    pub model: String,
    /// Exact reasoning effort selected for the bound provider request.
    #[serde(default)]
    pub reasoning_effort: ModelReasoningEffort,
    /// Immutable pricing-policy version used for the estimate.
    pub pricing_policy_version: String,
    /// Capacity to reserve before external execution.
    pub estimate: AiBudgetAmounts,
    /// Content-bound idempotency identifier for this provider start.
    pub idempotency_key: String,
    /// Latest time at which an unstarted reservation may be released.
    pub expires_at: OffsetDateTime,
}

/// Exact durable reservation returned by an atomic budget service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiBudgetReservation {
    id: AiBudgetReservationId,
    run_id: AiRunId,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_kind: ProviderKind,
    model: String,
    reasoning_effort: ModelReasoningEffort,
    pricing_policy_version: String,
    reserved: AiBudgetAmounts,
    actual: Option<AiBudgetAmounts>,
    state: AiBudgetReservationState,
    expires_at: OffsetDateTime,
}

impl AiBudgetReservation {
    /// Creates a reserved result after an implementation has atomically updated
    /// every applicable counter.
    ///
    /// This constructor performs no persistence. It exists for trusted custom
    /// [`AiBudgetService`] implementations; constructing the value alone does
    /// not prove that counters were reserved.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for invalid identifiers,
    /// versions, models, generations, or a zero run reservation. Expiry is
    /// evaluated against the caller-provided trusted clock when authorizing a
    /// provider call.
    #[allow(clippy::too_many_arguments)]
    pub fn new_reserved(
        id: AiBudgetReservationId,
        run_id: AiRunId,
        attempt_id: Uuid,
        lease_generation: i64,
        provider_kind: ProviderKind,
        model: impl Into<String>,
        pricing_policy_version: impl Into<String>,
        reserved: AiBudgetAmounts,
        expires_at: OffsetDateTime,
    ) -> Result<Self, AiError> {
        Self::new_reserved_with_reasoning_effort(
            id,
            run_id,
            attempt_id,
            lease_generation,
            provider_kind,
            model,
            ModelReasoningEffort::Unspecified,
            pricing_policy_version,
            reserved,
            expires_at,
        )
    }

    /// Creates a reserved result bound to one exact reasoning effort.
    ///
    /// This is the effort-aware counterpart to [`Self::new_reserved`].
    /// Custom durable budget services must use it when reconstructing an
    /// explicitly selected effort.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] under the same conditions as
    /// [`Self::new_reserved`].
    #[allow(clippy::too_many_arguments)]
    pub fn new_reserved_with_reasoning_effort(
        id: AiBudgetReservationId,
        run_id: AiRunId,
        attempt_id: Uuid,
        lease_generation: i64,
        provider_kind: ProviderKind,
        model: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        pricing_policy_version: impl Into<String>,
        reserved: AiBudgetAmounts,
        expires_at: OffsetDateTime,
    ) -> Result<Self, AiError> {
        let model = model.into();
        let pricing_policy_version = pricing_policy_version.into();
        if attempt_id.is_nil()
            || lease_generation < 0
            || model.trim().is_empty()
            || pricing_policy_version.trim().is_empty()
            || reserved.runs == 0
        {
            return Err(AiError::InvalidConfiguration(
                "invalid budget reservation binding".to_owned(),
            ));
        }
        Ok(Self {
            id,
            run_id,
            attempt_id,
            lease_generation,
            provider_kind,
            model,
            reasoning_effort,
            pricing_policy_version,
            reserved,
            actual: None,
            state: AiBudgetReservationState::Reserved,
            expires_at,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_persisted(
        id: AiBudgetReservationId,
        run_id: AiRunId,
        attempt_id: Uuid,
        lease_generation: i64,
        provider_kind: ProviderKind,
        model: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        pricing_policy_version: impl Into<String>,
        reserved: AiBudgetAmounts,
        actual: Option<AiBudgetAmounts>,
        state: AiBudgetReservationState,
        expires_at: OffsetDateTime,
    ) -> Result<Self, AiError> {
        let mut reservation = Self::new_reserved_with_reasoning_effort(
            id,
            run_id,
            attempt_id,
            lease_generation,
            provider_kind,
            model,
            reasoning_effort,
            pricing_policy_version,
            reserved,
            expires_at,
        )?;
        reservation.actual = actual;
        reservation.state = state;
        Ok(reservation)
    }

    /// Returns the durable reservation identifier.
    pub const fn id(&self) -> AiBudgetReservationId {
        self.id
    }

    /// Returns the exact reserved capacity.
    pub const fn reserved(&self) -> AiBudgetAmounts {
        self.reserved
    }

    /// Returns authoritative usage recorded during reconciliation, when known.
    pub const fn actual(&self) -> Option<AiBudgetAmounts> {
        self.actual
    }

    /// Returns the durable reservation state.
    pub const fn state(&self) -> AiBudgetReservationState {
        self.state
    }

    /// Returns the deadline for starting the bound provider call.
    pub const fn expires_at(&self) -> OffsetDateTime {
        self.expires_at
    }

    /// Returns the immutable pricing-policy version.
    pub fn pricing_policy_version(&self) -> &str {
        &self.pricing_policy_version
    }

    /// Converts a current exact reservation into the proof required by a
    /// provider call.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::BudgetDenied`] when the reservation is not
    /// active, has expired, or does not match the run, provider, model,
    /// output/tool-unit ceilings, attempt, or fencing generation.
    #[allow(clippy::too_many_arguments)]
    pub fn authorize_provider_call(
        &self,
        run_id: AiRunId,
        attempt_id: Uuid,
        lease_generation: i64,
        provider_kind: &ProviderKind,
        model: &str,
        requested_maximum_output_tokens: u64,
        requested_maximum_tool_units: u64,
        now: OffsetDateTime,
    ) -> Result<AuthorizedBudgetReservation, ProviderError> {
        self.authorize_provider_call_with_reasoning_effort(
            run_id,
            attempt_id,
            lease_generation,
            provider_kind,
            model,
            ModelReasoningEffort::Unspecified,
            requested_maximum_output_tokens,
            requested_maximum_tool_units,
            now,
        )
    }

    /// Authorizes one exact provider request including its selected reasoning
    /// effort.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::BudgetDenied`] under the same conditions as
    /// [`Self::authorize_provider_call`] and when the effort differs from the
    /// durable reservation.
    #[allow(clippy::too_many_arguments)]
    pub fn authorize_provider_call_with_reasoning_effort(
        &self,
        run_id: AiRunId,
        attempt_id: Uuid,
        lease_generation: i64,
        provider_kind: &ProviderKind,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        requested_maximum_output_tokens: u64,
        requested_maximum_tool_units: u64,
        now: OffsetDateTime,
    ) -> Result<AuthorizedBudgetReservation, ProviderError> {
        if self.state != AiBudgetReservationState::Reserved
            || now >= self.expires_at
            || self.run_id != run_id
            || self.attempt_id != attempt_id
            || self.lease_generation != lease_generation
            || &self.provider_kind != provider_kind
            || self.model != model
            || self.reasoning_effort != reasoning_effort
            || requested_maximum_output_tokens > self.reserved.output_tokens
            || requested_maximum_tool_units > self.reserved.tool_units
        {
            return Err(ProviderError::BudgetDenied);
        }
        Ok(AuthorizedBudgetReservation {
            reservation_id: self.id,
            run_id: self.run_id,
            provider_kind: self.provider_kind.clone(),
            model: self.model.clone(),
            reasoning_effort: self.reasoning_effort,
            maximum_output_tokens: self.reserved.output_tokens,
            maximum_tool_units: self.reserved.tool_units,
            expires_at: self.expires_at,
        })
    }
}

/// Opaque proof that capacity was atomically reserved for one exact provider call.
#[derive(Clone, Debug)]
pub struct AuthorizedBudgetReservation {
    reservation_id: AiBudgetReservationId,
    run_id: AiRunId,
    provider_kind: ProviderKind,
    model: String,
    reasoning_effort: ModelReasoningEffort,
    maximum_output_tokens: u64,
    maximum_tool_units: u64,
    expires_at: OffsetDateTime,
}

impl AuthorizedBudgetReservation {
    /// Returns the reservation identifier for usage/audit linkage.
    pub const fn reservation_id(&self) -> AiBudgetReservationId {
        self.reservation_id
    }

    pub(crate) fn matches(
        &self,
        run_id: AiRunId,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        now: OffsetDateTime,
    ) -> bool {
        self.run_id == run_id
            && &self.provider_kind == provider_kind
            && self.model == request.model
            && self.reasoning_effort == request.reasoning_effort
            && request.maximum_output_tokens.unwrap_or(0) <= self.maximum_output_tokens
            && request.maximum_builtin_tool_calls() <= self.maximum_tool_units
            && now < self.expires_at
    }
}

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

/// Transactional budget boundary implemented with `graphql-orm` operations.
#[async_trait]
pub trait AiBudgetService: Send + Sync {
    /// Atomically checks and reserves every applicable budget counter.
    ///
    /// # Errors
    ///
    /// Returns an error when principal freshness, scope/fence binding,
    /// idempotency, configuration, persistence, or any applicable capacity
    /// check fails.
    async fn reserve(
        &self,
        principal: &ResolvedPrincipal,
        request: AiBudgetReservationRequest,
    ) -> Result<AiBudgetReservation, AiError>;

    /// Reconciles actual usage or retains capacity for uncertain recovery.
    ///
    /// Orchestration must durably mark a reservation uncertain immediately
    /// before handing its already-authorized proof to provider transport. This
    /// prevents an unobserved/ambiguous call from later taking the ordinary
    /// unused-release path.
    ///
    /// # Errors
    ///
    /// Returns an error for stale principal/fence state, a conflicting replay,
    /// malformed usage, missing counters, or persistence failure.
    async fn reconcile(
        &self,
        principal: &ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
    ) -> Result<AiBudgetReconciliationResult, AiError>;

    /// Reconciles actual usage while recording optional 5-channel token
    /// sub-channels, harness attribution, and cache savings onto the immutable
    /// usage ledger.
    ///
    /// Replaying an already-committed reservation with identical non-default
    /// `details` is idempotent; replaying with conflicting non-default
    /// `details` returns [`AiError::Conflict`]. Calling [`Self::reconcile`]
    /// (default details) remains idempotent against an existing committed
    /// reservation.
    ///
    /// Implementations that do not override this method fall back to
    /// [`Self::reconcile`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::reconcile`], plus
    /// [`AiError::InvalidInput`] when sub-channel counts exceed total input or
    /// output tokens, or [`AiError::Conflict`] on a conflicting non-default
    /// detail replay.
    async fn reconcile_with_usage_details(
        &self,
        principal: &ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
        _details: AiUsageRecordingDetails,
    ) -> Result<AiBudgetReconciliationResult, AiError> {
        self.reconcile(principal, reconciliation).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_authorization_is_fenced_to_exact_reasoning_effort() {
        let run_id = AiRunId::new();
        let attempt_id = Uuid::new_v4();
        let now = OffsetDateTime::now_utc();
        let reservation = AiBudgetReservation::new_reserved_with_reasoning_effort(
            AiBudgetReservationId::new(),
            run_id,
            attempt_id,
            7,
            ProviderKind::OpenAi,
            "reviewed-model",
            ModelReasoningEffort::High,
            "pricing-v1",
            AiBudgetAmounts {
                output_tokens: 128,
                runs: 1,
                ..AiBudgetAmounts::default()
            },
            now + time::Duration::minutes(1),
        )
        .expect("effort-bound reservation should validate");
        reservation
            .authorize_provider_call_with_reasoning_effort(
                run_id,
                attempt_id,
                7,
                &ProviderKind::OpenAi,
                "reviewed-model",
                ModelReasoningEffort::High,
                128,
                0,
                now,
            )
            .expect("exact effort should authorize");
        for effort in [
            ModelReasoningEffort::Unspecified,
            ModelReasoningEffort::None,
            ModelReasoningEffort::Medium,
            ModelReasoningEffort::Max,
        ] {
            assert!(matches!(
                reservation.authorize_provider_call_with_reasoning_effort(
                    run_id,
                    attempt_id,
                    7,
                    &ProviderKind::OpenAi,
                    "reviewed-model",
                    effort,
                    128,
                    0,
                    now,
                ),
                Err(ProviderError::BudgetDenied)
            ));
        }
        assert!(matches!(
            reservation.authorize_provider_call(
                run_id,
                attempt_id,
                7,
                &ProviderKind::OpenAi,
                "reviewed-model",
                128,
                0,
                now,
            ),
            Err(ProviderError::BudgetDenied)
        ));
    }
}
