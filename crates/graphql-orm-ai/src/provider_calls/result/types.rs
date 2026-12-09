//! Core normalized provider tool-call and turn-result structs and accessors.

use std::sync::Arc;

use super::super::usage::AiProviderBuiltinUsage;
use crate::{
    AiBudgetAmounts, AiBudgetReservationId, AiEgressManifest, AiPersistedApplicationToolCall,
    ModelContinuationMode, ModelRequest, ProviderEvent, ProviderKind,
};

/// Exact custom application-tool request normalized from one provider turn.
///
/// Fields are private so callers cannot manufacture a provider-originated
/// request or swap its descriptor fingerprint before durable execution.
#[derive(Clone, Debug)]
pub struct AiProviderToolCall {
    pub(in crate::provider_calls) call_id: String,
    pub(in crate::provider_calls) tool_id: crate::AiToolId,
    pub(in crate::provider_calls) provider_name: String,
    pub(in crate::provider_calls) tool_fingerprint: String,
    pub(in crate::provider_calls) arguments: serde_json::Value,
}

impl AiProviderToolCall {
    /// Opaque provider call identifier.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Stable local registered tool identifier.
    pub fn tool_id(&self) -> &crate::AiToolId {
        &self.tool_id
    }

    /// Exact provider-facing name from the reviewed model definition.
    pub fn provider_name(&self) -> &str {
        &self.provider_name
    }

    /// Exact descriptor fingerprint exposed in the provider request.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Complete provider arguments. The durable tool service validates these
    /// again against the registered JSON Schema before resolver execution.
    pub fn arguments(&self) -> &serde_json::Value {
        &self.arguments
    }
}

/// Bounded normalized result of one successful provider turn.
///
/// The result can contain protected user/model content and is intended for the
/// trusted backend only. The caller must persist it through a fenced,
/// content-protected message/event writer before terminally completing the
/// run.
#[derive(Clone, Debug)]
pub struct AiProviderCallResult {
    pub(in crate::provider_calls) session_id: crate::AiSessionId,
    pub(in crate::provider_calls) run_id: crate::AiRunId,
    pub(in crate::provider_calls) attempt_id: uuid::Uuid,
    pub(in crate::provider_calls) lease_generation: i64,
    pub(in crate::provider_calls) provider_kind: ProviderKind,
    pub(in crate::provider_calls) provider_model: String,
    pub(in crate::provider_calls) events: Vec<ProviderEvent>,
    pub(in crate::provider_calls) usage: AiBudgetAmounts,
    pub(in crate::provider_calls) cached_input_tokens: u64,
    pub(in crate::provider_calls) builtin_usage: AiProviderBuiltinUsage,
    pub(in crate::provider_calls) provider_response_id: Option<String>,
    pub(in crate::provider_calls) budget_reservation_id: AiBudgetReservationId,
    pub(in crate::provider_calls) previous_response_id: Option<String>,
    pub(in crate::provider_calls) previous_continuation_reference: Option<String>,
    pub(in crate::provider_calls) tool_calls: Vec<AiProviderToolCall>,
    pub(in crate::provider_calls) request_snapshot: ModelRequest,
    pub(in crate::provider_calls) model_inference_manifest: AiEgressManifest,
    pub(in crate::provider_calls) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(in crate::provider_calls) interactive_tool_results: Vec<AiPersistedApplicationToolCall>,
    pub(in crate::provider_calls) native_control_receipts: Vec<crate::AiNativeToolControlReceipt>,
    pub(in crate::provider_calls) provider_session_claim: Option<crate::AiProviderSessionClaim>,
    pub(in crate::provider_calls) static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
    /// Whether the dispatching provider declared that it retains responses
    /// (`ProviderCapabilities::provider_retained_continuation`; for OpenAI the
    /// `store` flag it sent). Read from the registered provider at dispatch.
    pub(in crate::provider_calls) provider_retains_responses: bool,
}

impl AiProviderCallResult {
    /// Session bound to the provider turn.
    pub const fn session_id(&self) -> crate::AiSessionId {
        self.session_id
    }

    /// Run bound to the provider turn.
    pub const fn run_id(&self) -> crate::AiRunId {
        self.run_id
    }

    /// Attempt bound to the provider turn.
    pub const fn attempt_id(&self) -> uuid::Uuid {
        self.attempt_id
    }

    /// Fencing generation bound to the provider turn.
    pub const fn lease_generation(&self) -> i64 {
        self.lease_generation
    }

    /// Provider family used by the turn.
    pub fn provider_kind(&self) -> &ProviderKind {
        &self.provider_kind
    }

    /// Exact provider model used by the turn.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Exact reasoning effort used for this provider turn.
    pub const fn reasoning_effort(&self) -> crate::ModelReasoningEffort {
        self.request_snapshot.reasoning_effort
    }

    /// Normalized provider events in arrival order.
    pub fn events(&self) -> &[ProviderEvent] {
        &self.events
    }

    /// Authoritative budget usage committed for the provider turn.
    pub const fn usage(&self) -> AiBudgetAmounts {
        self.usage
    }

    /// Provider-reported cached input tokens retained for usage accounting.
    pub const fn cached_input_tokens(&self) -> u64 {
        self.cached_input_tokens
    }

    /// Authoritative completed provider-hosted call counts for this turn.
    pub const fn builtin_usage(&self) -> AiProviderBuiltinUsage {
        self.builtin_usage
    }

    /// Safe provider response reference, when emitted.
    pub fn provider_response_id(&self) -> Option<&str> {
        self.provider_response_id.as_deref()
    }

    /// Durable budget reservation/usage correlation identifier.
    pub const fn budget_reservation_id(&self) -> AiBudgetReservationId {
        self.budget_reservation_id
    }

    /// Prior provider response continued by this request, if any.
    pub fn previous_response_id(&self) -> Option<&str> {
        self.previous_response_id.as_deref()
    }

    pub(crate) fn previous_continuation_reference(&self) -> Option<&str> {
        self.previous_continuation_reference.as_deref()
    }

    pub(crate) fn replay_tool_transfers(&self) -> &[AiEgressManifest] {
        &self.replay_tool_transfers
    }

    pub(crate) fn request_snapshot(&self) -> &ModelRequest {
        &self.request_snapshot
    }

    pub(crate) fn model_inference_manifest(&self) -> &AiEgressManifest {
        &self.model_inference_manifest
    }

    /// Logical profile of the response when the provider retains it: an
    /// OpenAI response from a provider that sent `store: true`
    /// (`store_responses = true`, declared as
    /// `ProviderCapabilities::provider_retained_continuation`).
    pub(crate) fn retained_response_profile(&self) -> Option<String> {
        (self.provider_kind == ProviderKind::OpenAi
            && self.provider_retains_responses
            && self.request_snapshot.continuation_mode == ModelContinuationMode::ProviderRetained
            && self.provider_response_id.is_some())
        .then(|| self.model_inference_manifest.provider_profile_id.clone())
    }

    pub(crate) fn uses_stateless_continuation(&self) -> bool {
        self.request_snapshot.continuation_mode == ModelContinuationMode::StatelessReplay
    }

    /// Exact normalized custom application-tool requests in arrival order.
    pub fn tool_calls(&self) -> &[AiProviderToolCall] {
        &self.tool_calls
    }

    /// Durable results already executed through a provider-native in-flight
    /// dynamic-tool bridge during this turn.
    pub fn interactive_tool_results(&self) -> &[AiPersistedApplicationToolCall] {
        &self.interactive_tool_results
    }

    /// Durable runtime control replies; these never represent completed domain effects.
    pub fn native_control_receipts(&self) -> &[crate::AiNativeToolControlReceipt] {
        &self.native_control_receipts
    }

    pub(crate) fn provider_session_claim(&self) -> Option<&crate::AiProviderSessionClaim> {
        self.provider_session_claim.as_ref()
    }
}
