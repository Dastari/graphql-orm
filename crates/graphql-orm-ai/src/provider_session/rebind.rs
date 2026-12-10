use std::fmt;

use agql_auth::PrincipalReference;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{AiRunId, AiScope, AiSessionId};

use super::{
    AiProviderSessionBindingView, AiProviderSessionClaim, AiProviderSessionDescriptor,
    AiProviderSessionState, AiProviderSessionTurnPlan,
};

pub(crate) const MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL: Duration = Duration::minutes(1);

// Minted only after the checkpoint owner reopens and validates the full native outcome.
// No deserializer or public constructor turns a result body/hash into this proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AiVerifiedNativeContinuation {
    pub(crate) session_id: AiSessionId,
    pub(crate) run_id: AiRunId,
    pub(crate) attempt_id: Uuid,
    pub(crate) lease_generation: i64,
    pub(crate) checkpoint_id: Uuid,
    pub(crate) checkpoint_hash: String,
    pub(crate) tool_call_id: Uuid,
    pub(crate) tool_row_version: i64,
    pub(crate) approval_id: Uuid,
    pub(crate) outcome_hash: String,
}

#[derive(Clone, Debug)]
pub(crate) struct AiStaticOfferingResetReceipt {
    pub(crate) session_id: AiSessionId,
    pub(crate) run_id: AiRunId,
    pub(crate) attempt_id: Uuid,
    pub(crate) lease_generation: i64,
    pub(crate) original_continuation_reference: String,
    pub(crate) original_cursor_fingerprint: String,
    pub(crate) replacement_cursor_fingerprint: String,
    pub(crate) replacement_binding_id: Uuid,
    pub(crate) task_context_only: bool,
    pub(crate) cleanup_generation: i64,
    pub(crate) offering_fingerprint: String,
    pub(crate) outcome_hash: String,
}

/// SDK-owned request to change the offered static subset after an actual completed checkpoint.
///
/// It has no public constructor or deserializer. The checkpoint owner independently opens
/// the original completed outcome before this evidence can reach a sealed provider plan.
/// The request grants no provider input, image, application effect or human consent authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderStaticOfferingResetRequest {
    pub(crate) evidence: std::sync::Arc<AiVerifiedNativeContinuation>,
    pub(crate) planned: AiProviderSessionTurnPlan,
    pub(crate) desired_offering_fingerprint: String,
    pub(crate) definitely_unstarted_budget_denial: bool,
}

impl AiProviderStaticOfferingResetRequest {
    /// Exact immutable provider/model/registration contract retained across the reset.
    pub fn descriptor(&self) -> &AiProviderSessionDescriptor {
        self.planned.descriptor()
    }

    /// Exact SDK-derived newly offered definitions fingerprint, not a registration relabel.
    pub fn offering_fingerprint(&self) -> &str {
        &self.desired_offering_fingerprint
    }
}

/// Crate-issued authority to replace one exact deleted provider-session
/// generation during one exact current run fence.
///
/// Consumers cannot construct or alter this value. It contains no provider
/// cursor and grants no provider egress, tool, GraphQL, or application
/// authority. `AiProviderSessionService::rebind_for_run` rehydrates the
/// current principal and atomically revalidates every field before replacing
/// the tombstone under the current server-authored descriptor. Exact provider
/// absence severs the deleted generation from its historical descriptor; that
/// descriptor grants no authority over the replacement generation.
#[derive(Clone, PartialEq, Eq)]
pub struct AiProviderSessionRebindAuthorization {
    pub(crate) binding_id: Uuid,
    pub(crate) session_id: AiSessionId,
    pub(crate) run_id: AiRunId,
    pub(crate) attempt_id: Uuid,
    pub(crate) run_lease_generation: i64,
    pub(crate) binding_row_version: i64,
    pub(crate) binding_claim_generation: i64,
    pub(crate) cleanup_generation: i64,
    pub(crate) provider_absence_observed_at: OffsetDateTime,
    pub(crate) expires_at: OffsetDateTime,
    pub(crate) principal_reference: PrincipalReference,
    pub(crate) scope: AiScope,
    pub(crate) descriptor: AiProviderSessionDescriptor,
    pub(crate) transcript_fingerprint: String,
    pub(crate) static_offering_reset: Option<AiProviderStaticOfferingResetRequest>,
}

impl AiProviderSessionRebindAuthorization {
    /// Exact run authorized to replace the deleted generation.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Short-lived authorization expiry, additionally bounded by the run
    /// lease expiry.
    pub const fn expires_at(&self) -> OffsetDateTime {
        self.expires_at
    }
}

impl fmt::Debug for AiProviderSessionRebindAuthorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiProviderSessionRebindAuthorization")
            .field("expires_at", &self.expires_at)
            .field("binding", &"[REDACTED]")
            .field("run_fence", &"[REDACTED]")
            .field("principal", &"[REDACTED]")
            .field("scope", &"[REDACTED]")
            .field("provider_descriptor", &"[REDACTED]")
            .field("transcript", &"[REDACTED]")
            .finish()
    }
}

/// Authoritative disposition of one provider session for a planned run.
///
/// The host may create an empty provider session only for [`Self::New`] or
/// [`Self::RebindAllowed`]. Every other state remains unavailable until its
/// owning lifecycle operation completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiProviderSessionRunDisposition {
    /// No binding or tombstone exists for the AI session.
    New,
    /// The exact active binding can be claimed and resumed.
    Resume(Box<AiProviderSessionBindingView>),
    /// A confirmed wait was already reclaimed for this exact run fence.
    Reclaimed(Box<AiProviderSessionClaim>),
    /// Exact provider absence was proven and this run may replace the
    /// tombstone once under its current server-authored descriptor.
    RebindAllowed(Box<AiProviderSessionRebindAuthorization>),
    /// A binding exists but cannot safely serve the planned run.
    Unavailable(AiProviderSessionState),
}
