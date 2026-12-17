use std::sync::Arc;

use crate::{
    AiBudgetReservationId, AiEgressManifest, AiError, AiResolvedProviderAttachment, AiRunId,
    AiSessionId, AuthorizedBudgetReservation, AuthorizedEgress,
};

/// Manifest retention value required before a provider adapter may retain a
/// response for stateful continuation.
pub const AI_EGRESS_RETENTION_PROVIDER_RESPONSE: &str = "provider_response";

/// One exact egress manifest paired with its unforgeable allow proof.
#[derive(Clone, Debug)]
pub(super) struct AuthorizedProviderTransfer {
    pub(super) manifest: AiEgressManifest,
    pub(super) proof: AuthorizedEgress,
}

pub(crate) const CONTEXT_COMPACTION_PURPOSE: &str = "context_compaction";

/// Crate-private per-dispatch side channel carrying optional 5-channel token
/// sub-counts (`cache_write_input_tokens`) and harness attribution from
/// in-crate local harness adapters to [`crate::AiBudgetService::reconcile_with_usage_details`]
/// without altering [`crate::ProviderEvent::Usage`] (D3(a)).
#[derive(Clone)]
pub(crate) struct UsageDetailsChannel {
    slot: Arc<std::sync::Mutex<Option<crate::AiUsageRecordingDetails>>>,
}

impl std::fmt::Debug for UsageDetailsChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("UsageDetailsChannel(<redacted>)")
    }
}

impl UsageDetailsChannel {
    pub(crate) fn new() -> Self {
        Self {
            slot: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    #[cfg(any(feature = "provider-claude-code", feature = "provider-antigravity-acp"))]
    pub(crate) fn record(
        &self,
        details: crate::AiUsageRecordingDetails,
    ) -> Result<(), crate::ProviderError> {
        let mut guard = self
            .slot
            .lock()
            .map_err(|_| crate::ProviderError::Rejected)?;
        if guard.is_some() {
            return Err(crate::ProviderError::Rejected);
        }
        *guard = Some(details);
        Ok(())
    }

    pub(crate) fn take(&self) -> Option<crate::AiUsageRecordingDetails> {
        self.slot.lock().ok().and_then(|mut guard| guard.take())
    }
}

/// Safe context accompanying a provider call.
///
/// Fields are private so an authorized manifest cannot be swapped after this
/// context is created. Provider adapters must call [`Self::validate_request`]
/// immediately before transport egress.
#[derive(Clone, Debug)]
pub struct ProviderRequestContext {
    pub(super) session_id: AiSessionId,
    pub(super) run_id: AiRunId,
    pub(super) run_binding: Option<crate::AiProviderRunBinding>,
    pub(super) provider_session: Option<crate::AiOpenedProviderSession>,
    pub(super) correlation_id: String,
    pub(super) budget: AuthorizedBudgetReservation,
    pub(super) transfers: Vec<AuthorizedProviderTransfer>,
    pub(super) compaction_admitted: bool,
    pub(super) compaction_admission: Option<Box<crate::runtime::CompactionDispatchAdmission>>,
    pub(super) resolved_attachments: Vec<AiResolvedProviderAttachment>,
    pub(super) retained_tool_images: Vec<crate::AiResolvedToolImage>,
    pub(super) static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
    pub(super) tool_source_delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
    pub(super) usage_details: Option<UsageDetailsChannel>,
}

impl ProviderRequestContext {
    /// Creates a context with its required model-inference transfer.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::EgressDenied`] when proof, session, or run does not
    /// match the manifest exactly.
    pub fn new(
        session_id: AiSessionId,
        run_id: AiRunId,
        correlation_id: impl Into<String>,
        budget: AuthorizedBudgetReservation,
        manifest: AiEgressManifest,
        proof: AuthorizedEgress,
    ) -> Result<Self, AiError> {
        Self {
            session_id,
            run_id,
            run_binding: None,
            provider_session: None,
            correlation_id: correlation_id.into(),
            budget,
            transfers: Vec::new(),
            compaction_admitted: false,
            compaction_admission: None,
            resolved_attachments: Vec::new(),
            retained_tool_images: Vec::new(),
            static_offering_reset_receipt: None,
            tool_source_delivery: None,
            usage_details: None,
        }
        .with_authorized_transfer(manifest, proof)
    }

    /// Session ID.
    pub fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Run ID.
    pub fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Exact current run-scoped provider resource binding, when installed.
    ///
    /// This identity grants no provider transport, interruption, egress,
    /// budget, tool, cancellation, or persistence authority.
    pub const fn run_binding(&self) -> Option<crate::AiProviderRunBinding> {
        self.run_binding
    }

    /// Freshly authorized retained provider session for this exact request.
    pub fn provider_session(&self) -> Option<&crate::AiOpenedProviderSession> {
        self.provider_session.as_ref()
    }

    /// Correlation ID.
    pub fn correlation_id(&self) -> &str {
        &self.correlation_id
    }

    /// Decision IDs suitable for redacted audit linkage.
    pub fn egress_decision_ids(&self) -> impl Iterator<Item = crate::AiEgressDecisionId> + '_ {
        self.transfers
            .iter()
            .map(|transfer| transfer.proof.decision_id())
    }

    /// Budget reservation identifier suitable for usage/audit linkage.
    pub fn budget_reservation_id(&self) -> AiBudgetReservationId {
        self.budget.reservation_id()
    }
}
