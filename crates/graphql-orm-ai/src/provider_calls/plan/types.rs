//! Core provider call plan and tool-rule binding structs.

use std::sync::Arc;

use crate::{
    AiApprovalRule, AiBudgetReservationRequest, AiEgressManifest, ModelRequest, ProviderKind,
    ToolMaturity,
};

/// Server-authored, exact plan for one provider call.
///
/// Custom application tools are accepted only by [`Self::new_with_tools`],
/// which verifies every definition against an exact registered descriptor and
/// an explicit fingerprint-bound policy set. This plan is still only one
/// provider turn; durable tool execution and continuation use the dedicated
/// fenced tool-call service and bounded loop guard.
#[derive(Clone, Debug)]
pub struct AiProviderCallPlan {
    pub(in crate::provider_calls) provider_kind: ProviderKind,
    pub(in crate::provider_calls) request: ModelRequest,
    pub(in crate::provider_calls) budget: AiBudgetReservationRequest,
    pub(in crate::provider_calls) transfers: Vec<AiEgressManifest>,
    pub(in crate::provider_calls) correlation_id: String,
    pub(in crate::provider_calls) tool_rule_bindings: Vec<AiPlanToolRuleBinding>,
    pub(in crate::provider_calls) classified_native: bool,
    pub(in crate::provider_calls) capability_offering:
        Option<crate::capability_delivery::AiCapabilityOfferingPlanGuard>,
    pub(in crate::provider_calls) native_reset_evidence:
        Option<Arc<crate::provider_session::AiVerifiedNativeContinuation>>,
    /// Admitted on the per-turn share only; redeemable solely through a provider session whose
    /// registered adapter freezes its tool surface.
    pub(in crate::provider_calls) frozen_tool_surface_admission: bool,
    pub(in crate::provider_calls) task_context:
        Option<Arc<crate::AiPreparedTaskContinuationContext>>,
    pub(in crate::provider_calls) replan_continuation: Option<Arc<crate::AiAgentContinuation>>,
    pub(in crate::provider_calls) task_context_only: bool,
    pub(in crate::provider_calls) static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
}

#[derive(Clone, Debug)]
pub(in crate::provider_calls) struct AiPlanToolRuleBinding {
    pub(in crate::provider_calls) fingerprint: String,
    pub(in crate::provider_calls) maturity: ToolMaturity,
    pub(in crate::provider_calls) approval: AiApprovalRule,
}
