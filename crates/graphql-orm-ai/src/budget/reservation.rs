use time::OffsetDateTime;
use uuid::Uuid;

#[cfg(doc)]
use super::AiBudgetService;
use super::{AiBudgetAmounts, AiBudgetReservationState};
use crate::{
    AiBudgetReservationId, AiError, AiRunId, ModelReasoningEffort, ModelRequest, ProviderError,
    ProviderKind,
};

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
