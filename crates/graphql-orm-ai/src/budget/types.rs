use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AiRunId, AiScope, AiSessionId, ModelReasoningEffort, ProviderKind};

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
