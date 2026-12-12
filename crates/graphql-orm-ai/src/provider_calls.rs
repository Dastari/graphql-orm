//! Security-ordered execution of one provider call for a fenced run.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use agql_auth::{Clock, ResolvedPrincipal};
use async_trait::async_trait;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::orm_support::heap_future;

use crate::{
    AiAgentRuleResolution, AiApprovalRule, AiBudgetAmounts, AiBudgetReconciliation,
    AiBudgetReconciliationOutcome, AiBudgetReservation, AiBudgetReservationId,
    AiBudgetReservationRequest, AiBudgetService, AiEgressCapability, AiEgressDecisionAudit,
    AiEgressManifest, AiError, AiLiveDeltaBatch, AiLiveDeltaCoalescer, AiLiveDeltaCoalescerLimits,
    AiLiveDeltaPersistenceContext, AiLiveDeltaSink, AiPersistedApplicationToolCall,
    AiProviderActivity, AiProviderActivityCoalescer, AiProviderActivitySink,
    AiProviderAttachmentRequest, AiProviderAttachmentResolver, AiProviderFailureCategory,
    AiProviderFailureDiagnosticSink, AiResolvedProviderAttachment, AiRuleProviderCapability,
    AiRuleRunUsage, AiRunLease, AiRunState, AiRuntime, AiScope, AiSessionAction, AiToolPolicySet,
    ModelBuiltinTool, ModelContinuation, ModelContinuationMode, ModelConversationMessage,
    ModelConversationToolCall, ModelInputBlock, ModelRequest, ProviderDynamicToolCall,
    ProviderDynamicToolResponder, ProviderDynamicToolResult, ProviderError, ProviderEvent,
    ProviderKind, ProviderRequestContext, ToolMaturity, classify_safe_application_tool_error,
};

mod tool_media;
use tool_media::{
    ordinary_attachment_bytes, ordinary_attachment_count, retained_image_egress_bytes,
    validate_combined_media_batch,
};
mod static_offering;
pub use static_offering::AiUnstartedStaticOfferingReplan;
mod tool_source_delivery;
pub(crate) use tool_source_delivery::ToolSourceDelivery;

#[path = "provider_maintenance.rs"]
pub(crate) mod maintenance;

const MAXIMUM_PROVIDER_TRANSFERS: usize = 288;

// Await this inside select! alongside the provider, never in a selected branch.
// The provider can own the lease while awaiting an inline tool. Selecting only
// the timer and subsequently waiting for the lease would stop polling its owner.
async fn lease_after_delay(
    lease: &Mutex<AiRunLease>,
    delay: std::time::Duration,
) -> tokio::sync::MutexGuard<'_, AiRunLease> {
    tokio::time::sleep(delay).await;
    lease.lock().await
}

enum LiveProviderPoll {
    Event(Option<Result<ProviderEvent, ProviderError>>),
    Flush(Box<AiRunLease>),
}

async fn next_live_provider_event(
    stream: &mut crate::ProviderEventStream,
    lease: &Mutex<AiRunLease>,
    delay: std::time::Duration,
) -> LiveProviderPoll {
    tokio::select! {
        event = stream.next() => LiveProviderPoll::Event(event),
        guard = lease_after_delay(lease, delay) => LiveProviderPoll::Flush(Box::new(guard.clone())),
    }
}

/// Content-free exact conservative requirement for the final bound provider
/// request after continuation and provider projections are installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderEgressRequirement {
    /// Conservative final serialized bytes.
    pub bytes: u64,
    /// Deterministic conservative token ceiling.
    pub tokens: u64,
    /// Highest classifications represented by referenced sources.
    pub classifications: BTreeSet<crate::DataClassification>,
    /// Redacted stable source references; never source content.
    pub source_references: BTreeSet<(String, String)>,
}

/// Deployment-owned bounds for a single normalized provider stream.
///
/// Adjacent text, visible-summary, and same-call argument fragments share a
/// retained event up to the individual byte bound. The event count bounds this
/// retained representation; cumulative bytes still count every incoming frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderCallLimits {
    maximum_events: usize,
    maximum_event_bytes: usize,
    maximum_total_event_bytes: usize,
    maximum_tool_calls: usize,
    maximum_builtin_tool_calls: usize,
}

impl AiProviderCallLimits {
    /// Creates validated provider-stream bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless event count is within
    /// `1..=65_536`, individual and total byte limits are positive, the total
    /// is at least the individual limit, and both are at most 64 MiB.
    pub fn new(
        maximum_events: usize,
        maximum_event_bytes: usize,
        maximum_total_event_bytes: usize,
    ) -> Result<Self, AiError> {
        const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
        if !(1..=65_536).contains(&maximum_events)
            || maximum_event_bytes == 0
            || maximum_event_bytes > MAXIMUM_BYTES
            || maximum_total_event_bytes < maximum_event_bytes
            || maximum_total_event_bytes > MAXIMUM_BYTES
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-call stream limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_events,
            maximum_event_bytes,
            maximum_total_event_bytes,
            maximum_tool_calls: 8,
            maximum_builtin_tool_calls: 8,
        })
    }

    /// Sets the maximum number of custom application-tool calls accepted in
    /// one provider turn.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is within
    /// `1..=1_024`. The final slot is reserved for a persisted, model-visible
    /// limit response so an inline provider can summarize without another tool.
    pub fn with_maximum_tool_calls(mut self, maximum_tool_calls: usize) -> Result<Self, AiError> {
        if !(1..=1_024).contains(&maximum_tool_calls) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-call tool limit".to_owned(),
            ));
        }
        self.maximum_tool_calls = maximum_tool_calls;
        Ok(self)
    }

    /// Maximum custom application-tool calls accepted in one provider turn.
    pub const fn maximum_tool_calls(self) -> usize {
        self.maximum_tool_calls
    }

    /// Sets the deployment maximum for provider-hosted tool calls in one turn.
    ///
    /// A request must carry an equal or narrower provider-enforced ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is within
    /// `1..=64`.
    pub fn with_maximum_builtin_tool_calls(
        mut self,
        maximum_builtin_tool_calls: usize,
    ) -> Result<Self, AiError> {
        if !(1..=64).contains(&maximum_builtin_tool_calls) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-call built-in tool limit".to_owned(),
            ));
        }
        self.maximum_builtin_tool_calls = maximum_builtin_tool_calls;
        Ok(self)
    }

    /// Deployment maximum for provider-hosted tool calls in one turn.
    pub const fn maximum_builtin_tool_calls(self) -> usize {
        self.maximum_builtin_tool_calls
    }
}

/// Deployment raw-byte and cardinality limits for provider attachment reopening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderAttachmentResolutionLimits {
    maximum_attachments: usize,
    maximum_attachment_bytes: u64,
    maximum_total_bytes: u64,
}

impl AiProviderAttachmentResolutionLimits {
    /// Creates validated resolver limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless attachment count is in
    /// `1..=32`, per-object bytes are in `1..=100 MiB`, total bytes are at
    /// least the object limit, and total bytes do not exceed 100 MiB.
    pub fn new(
        maximum_attachments: usize,
        maximum_attachment_bytes: u64,
        maximum_total_bytes: u64,
    ) -> Result<Self, AiError> {
        if !(1..=32).contains(&maximum_attachments)
            || !(1..=100 * 1024 * 1024).contains(&maximum_attachment_bytes)
            || maximum_total_bytes < maximum_attachment_bytes
            || maximum_total_bytes > 100 * 1024 * 1024
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider attachment resolution limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_attachments,
            maximum_attachment_bytes,
            maximum_total_bytes,
        })
    }

    /// Maximum exact attachment inputs in one turn.
    pub const fn maximum_attachments(self) -> usize {
        self.maximum_attachments
    }

    /// Maximum raw bytes reopened for one attachment.
    pub const fn maximum_attachment_bytes(self) -> u64 {
        self.maximum_attachment_bytes
    }

    /// Maximum combined raw bytes reopened for one turn.
    pub const fn maximum_total_bytes(self) -> u64 {
        self.maximum_total_bytes
    }
}

impl Default for AiProviderAttachmentResolutionLimits {
    fn default() -> Self {
        Self {
            maximum_attachments: 8,
            maximum_attachment_bytes: 25 * 1024 * 1024,
            maximum_total_bytes: 50 * 1024 * 1024,
        }
    }
}

/// Server-authored, exact plan for one provider call.
///
/// Custom application tools are accepted only by [`Self::new_with_tools`],
/// which verifies every definition against an exact registered descriptor and
/// an explicit fingerprint-bound policy set. This plan is still only one
/// provider turn; durable tool execution and continuation use the dedicated
/// fenced tool-call service and bounded loop guard.
#[derive(Clone, Debug)]
pub struct AiProviderCallPlan {
    provider_kind: ProviderKind,
    request: ModelRequest,
    budget: AiBudgetReservationRequest,
    transfers: Vec<AiEgressManifest>,
    correlation_id: String,
    tool_rule_bindings: Vec<AiPlanToolRuleBinding>,
    classified_native: bool,
    capability_offering: Option<crate::capability_delivery::AiCapabilityOfferingPlanGuard>,
    native_reset_evidence: Option<Arc<crate::provider_session::AiVerifiedNativeContinuation>>,
    /// Admitted on the per-turn share only; redeemable solely through a provider session whose
    /// registered adapter freezes its tool surface.
    frozen_tool_surface_admission: bool,
    task_context: Option<Arc<crate::AiPreparedTaskContinuationContext>>,
    replan_continuation: Option<Arc<crate::AiAgentContinuation>>,
    task_context_only: bool,
    static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
}

#[derive(Clone, Debug)]
struct AiPlanToolRuleBinding {
    fingerprint: String,
    maturity: ToolMaturity,
    approval: AiApprovalRule,
}

/// Input-token admission of one prepared task-context continuation.
///
/// Returns `Ok(false)` when the reservation covers the whole sealed figure, and `Ok(true)` when
/// a provider-retained continuation's reservation covers only the per-turn share (the whole
/// figure minus the tool surface frozen at registration). The caller must then redeem the
/// admission only through a provider session that proves the frozen surface.
fn task_context_budget_admission(
    reserved_input_tokens: u64,
    whole_tokens: u64,
    tool_surface_tokens: u64,
    provider_retained_continuation: bool,
) -> Result<bool, AiError> {
    if reserved_input_tokens >= whole_tokens {
        return Ok(false);
    }
    if provider_retained_continuation
        && reserved_input_tokens >= whole_tokens.saturating_sub(tool_surface_tokens)
    {
        return Ok(true);
    }
    Err(AiError::PreTransportBudgetDenied)
}

#[cfg(test)]
mod frozen_tool_surface_budget_tests {
    use super::*;

    // A retained Codex-style request: a large generated catalogue frozen at registration and a
    // small task-context continuation, sized with the real conservative projection helpers.
    fn request(tool_count: usize, task_context_bytes: usize) -> ModelRequest {
        let tool = |index: usize| crate::ModelToolDefinition {
            tool_id: format!("records.read_{index}"),
            provider_name: format!("records_read_{index}"),
            fingerprint: "f".repeat(64),
            description: "Read one generated record page with bounded filters.".repeat(8),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"first": {"type": "integer"}, "after": {"type": "string"}},
                "required": ["first"],
                "additionalProperties": false,
            }),
            strict: false,
            defer_loading: false,
        };
        ModelRequest {
            model: "reviewed-model".to_owned(),
            instructions: vec!["Continue the approved task.".to_owned()],
            input: vec![crate::ModelInputBlock::Text {
                text: "c".repeat(task_context_bytes),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: (0..tool_count).map(tool).collect(),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(1_024),
        }
    }

    fn figures(request: &ModelRequest) -> (u64, u64) {
        let kind = ProviderKind::LocalHarness;
        (
            request.conservative_provider_egress_tokens(&kind).unwrap(),
            request
                .conservative_provider_tool_surface_tokens(&kind)
                .unwrap(),
        )
    }

    #[test]
    fn frozen_surface_larger_than_the_reservation_admits_a_small_task_context() {
        let reservation = 100_000;
        let (whole, surface) = figures(&request(250, 4_000));
        assert!(
            surface > reservation && whole > reservation,
            "{whole} {surface}"
        );
        assert!(whole - surface < reservation);
        assert!(matches!(
            task_context_budget_admission(reservation, whole, surface, true),
            Ok(true)
        ));
        // A reservation covering the whole figure keeps the ordinary admission.
        assert!(matches!(
            task_context_budget_admission(whole, whole, surface, true),
            Ok(false)
        ));
    }

    #[test]
    fn task_context_alone_above_the_reservation_is_still_denied() {
        let reservation = 100_000;
        let (whole, surface) = figures(&request(250, 120_000));
        assert!(whole - surface > reservation);
        assert!(matches!(
            task_context_budget_admission(reservation, whole, surface, true),
            Err(AiError::PreTransportBudgetDenied)
        ));
        // Without a provider-retained continuation the surface travels with the turn.
        let (whole, surface) = figures(&request(250, 4_000));
        assert!(matches!(
            task_context_budget_admission(reservation, whole, surface, false),
            Err(AiError::PreTransportBudgetDenied)
        ));
    }
}

/// Why a planned provider turn cannot be dispatched after a durable-wait
/// admission ([`AiProviderCallPlan::withhold_subscription_results`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionAdmissionFailure {
    /// The turn would deliver a refused result now.
    Refused(crate::AiSubscriptionResultRefusal),
    /// Admission or the marker's exact replay and egress binding could not
    /// be proved.
    Unapplied,
}

impl AiSubscriptionAdmissionFailure {
    /// The durable code a refused turn records.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Refused(refusal) => refusal.code(),
            Self::Unapplied => "subscription_result_admission_failed",
        }
    }
}

const WITHHELD_REPLAY_SOURCE: &str = "withheld_subscription_result";

#[derive(Clone, Copy)]
pub(crate) enum ReplayToolSource {
    Application(uuid::Uuid),
    Subscription(uuid::Uuid),
}

/// The durable origin of a replay transfer and, for a withheld marker, the
/// original manifest hash. A marker does not retain the payload's source.
pub(crate) fn replay_tool_source(
    manifest: &AiEgressManifest,
) -> Option<(ReplayToolSource, Option<&str>)> {
    let [source] = manifest.sources.as_slice() else {
        return None;
    };
    match source.kind.as_str() {
        WITHHELD_REPLAY_SOURCE => {
            let (family, reference) = source.reference.split_once(':')?;
            let (id, hash) = reference.split_once(':')?;
            let id = crate::tool_media::source_call_hint(id)?;
            if !crate::valid_sha256(hash)
                || source.classification != crate::DataClassification::Public
                || source.trust != crate::AiSourceTrust::TrustedRuntime
                || manifest.estimated_tokens != 0
                || manifest.attachment_count != 0
            {
                return None;
            }
            let origin = match family {
                "application" => ReplayToolSource::Application(id),
                "subscription" => ReplayToolSource::Subscription(id),
                _ => return None,
            };
            Some((origin, Some(hash)))
        }
        "application_tool_result" => Some((
            ReplayToolSource::Application(crate::tool_media::source_call_hint(&source.reference)?),
            None,
        )),
        "application_subscription_event" | "subscription_wait_outcome" => {
            let (id, suffix) = source.reference.strip_prefix("v1:")?.split_once(':')?;
            let valid = match source.kind.as_str() {
                "application_subscription_event" => {
                    source.trust == crate::AiSourceTrust::ResolverResult
                        && crate::valid_sha256(suffix)
                }
                _ => {
                    source.trust == crate::AiSourceTrust::TrustedRuntime
                        && matches!(suffix, "timeout" | "event_limit")
                }
            };
            if !valid {
                return None;
            }
            Some((
                ReplayToolSource::Subscription(crate::tool_media::source_call_hint(id)?),
                None,
            ))
        }
        _ => None,
    }
}

/// The fixed model-facing substitute for a withheld replay result. Choose the
/// largest marker that fits within the original serialized output's size.
pub(crate) fn withheld_subscription_output(
    refusal: crate::AiSubscriptionResultRefusal,
    maximum_bytes: usize,
) -> Option<serde_json::Value> {
    [
        serde_json::json!({
            "historicalToolContentWithheld": true,
            "executionRepeated": false,
            "reason": refusal.code(),
        }),
        serde_json::json!({"historicalToolContentWithheld": true}),
        serde_json::json!({}),
    ]
    .into_iter()
    .find(|marker| marker.to_string().len() <= maximum_bytes)
}

pub(crate) fn valid_withheld_replay_output(
    manifest: &AiEgressManifest,
    call_id: &str,
    tool_id: &str,
    output: &serde_json::Value,
) -> bool {
    let bytes = output.to_string().len();
    manifest.estimated_bytes == crate::provider::tool_result_egress_bytes(call_id, tool_id, output)
        && [
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
            crate::AiSubscriptionResultRefusal::CapabilityStale,
        ]
        .into_iter()
        .any(|refusal| withheld_subscription_output(refusal, bytes).as_ref() == Some(output))
}

pub(crate) fn withheld_replay_manifest(
    original: &AiEgressManifest,
    call_id: &str,
    tool_id: &str,
    marker: &serde_json::Value,
) -> Option<AiEgressManifest> {
    let (origin, None) = replay_tool_source(original)? else {
        return None;
    };
    let (family, id) = match origin {
        ReplayToolSource::Application(id) => ("application", id),
        ReplayToolSource::Subscription(id) => ("subscription", id),
    };
    let mut withheld = original.clone();
    withheld.sources = vec![crate::AiDataSourceRef {
        kind: WITHHELD_REPLAY_SOURCE.to_owned(),
        reference: format!("{family}:{id}:{}", original.stable_hash()),
        classification: crate::DataClassification::Public,
        trust: crate::AiSourceTrust::TrustedRuntime,
    }];
    withheld.estimated_bytes = crate::provider::tool_result_egress_bytes(call_id, tool_id, marker);
    withheld.estimated_tokens = 0;
    withheld.attachment_count = 0;
    Some(withheld)
}

impl AiProviderCallPlan {
    /// Applies a final durable-wait admission
    /// ([`crate::AiAgentCheckpointAdopter::admit_subscription_results`]) to
    /// this planned turn. Hosts that drive provider turns themselves call it
    /// immediately before [`AiProviderCallExecutor::execute`].
    ///
    /// A refused result this turn would deliver now (a tool result in the
    /// request input) refuses the turn. A refused result in stateless replay
    /// history is replaced with a fixed marker. The result and inference
    /// manifests are updated for the replacement, within the original budget
    /// ceiling. Returns whether history changed. An
    /// [`crate::AiAgentLoopGuard`] must then be rebound to the new chain with
    /// [`crate::AiAgentLoopGuard::rebind_withheld_history`].
    ///
    /// # Errors
    ///
    /// Returns [`AiSubscriptionAdmissionFailure::Refused`] for a refused
    /// result delivered now and [`AiSubscriptionAdmissionFailure::Unapplied`]
    /// if the marker cannot be bound to the replay transfer and budget.
    pub fn withhold_subscription_results(
        &mut self,
        withheld: &[crate::AiWithheldSubscriptionResult],
    ) -> Result<bool, AiSubscriptionAdmissionFailure> {
        if withheld.is_empty() {
            return Ok(false);
        }
        let refusal_of = |call_id: &str| {
            withheld
                .iter()
                .find(|result| result.provider_call_id() == call_id)
                .map(crate::AiWithheldSubscriptionResult::refusal)
        };
        for input in &self.request.input {
            if let ModelInputBlock::ToolResult { call_id, .. } = input
                && let Some(refusal) = refusal_of(call_id)
            {
                return Err(AiSubscriptionAdmissionFailure::Refused(refusal));
            }
        }
        let Some(ModelContinuation::StatelessConversation { messages, .. }) =
            &self.request.continuation
        else {
            return Ok(false);
        };
        if !messages.iter().any(|message| {
            matches!(message, ModelConversationMessage::Tool { call_id, .. }
                if refusal_of(call_id).is_some())
        }) {
            return Ok(false);
        }

        // Continuations append transfers in message order, then append
        // transfers for the current input. Stage all changes together so a
        // failed binding cannot leave a partially rewritten plan.
        let failed = AiSubscriptionAdmissionFailure::Unapplied;
        let mut request = self.request.clone();
        let mut transfers = self.transfers.clone();
        let Some(ModelContinuation::StatelessConversation { messages, .. }) =
            &mut request.continuation
        else {
            return Err(failed);
        };
        let mut tool_transfers = transfers
            .iter_mut()
            .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult);
        let mut replaced_sources = Vec::new();
        for message in messages {
            let ModelConversationMessage::Tool {
                call_id,
                tool_id,
                output,
                ..
            } = message
            else {
                continue;
            };
            let transfer = tool_transfers.next().ok_or(failed)?;
            let Some(refusal) = refusal_of(call_id) else {
                continue;
            };
            if replay_tool_source(transfer).is_some_and(|(_, hash)| hash.is_some()) {
                if !valid_withheld_replay_output(transfer, call_id, tool_id, output) {
                    return Err(failed);
                }
                continue;
            }
            let marker =
                withheld_subscription_output(refusal, output.to_string().len()).ok_or(failed)?;
            let replacement =
                withheld_replay_manifest(transfer, call_id, tool_id, &marker).ok_or(failed)?;
            replaced_sources.push(transfer.sources[0].clone());
            *transfer = replacement;
            *output = marker;
        }
        if tool_transfers.count()
            != request
                .input
                .iter()
                .filter(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
                .count()
        {
            return Err(failed);
        }
        if replaced_sources.is_empty() {
            return Ok(false);
        }
        let bytes = request
            .conservative_provider_egress_bytes(&self.provider_kind)
            .map_err(|_| failed)?;
        let inference = transfers
            .iter_mut()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .ok_or(failed)?;
        if bytes
            > self
                .request
                .conservative_provider_egress_bytes(&self.provider_kind)
                .map_err(|_| failed)?
        {
            return Err(failed);
        }
        inference.estimated_bytes = bytes;
        inference.estimated_tokens = bytes;
        inference
            .sources
            .retain(|source| !replaced_sources.contains(source));

        self.request = request;
        self.transfers = transfers;
        self.replan_continuation = None;
        Ok(true)
    }

    /// The chain reference of this plan's continuation and input, as the
    /// provider executor records it and an [`crate::AiAgentLoopGuard`]
    /// expects it.
    pub fn continuation_chain_reference(&self) -> Option<String> {
        self.request
            .continuation
            .as_ref()
            .and_then(|continuation| continuation.chain_reference(&self.request.input))
    }

    /// Creates and statically binds a provider call to its budget and egress
    /// manifests.
    ///
    /// Exactly one model-inference manifest is required. Attachment and
    /// provider-built-in capabilities require their own additional manifests.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed request/correlation,
    /// custom tools, mismatched provider/model/session/run/scope, duplicate or
    /// absent model-inference manifest, duplicate manifest, or more than 288
    /// transfers. The larger bound accommodates an exact proof for each item
    /// in one bounded stateless tool-result replay.
    pub fn new(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
    ) -> Result<Self, AiError> {
        Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            false,
        )
    }

    fn new_internal(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: String,
        allow_bound_tools: bool,
    ) -> Result<Self, AiError> {
        // A plan is cloned, retried and stored, so it holds entity-reference
        // handles only, whatever the caller supplied. The byte estimate
        // sealed below reserves room for what each handle may resolve to at
        // dispatch.
        crate::withhold_request_entity_references(&mut request);
        request
            .validate()
            .map_err(|_| AiError::InvalidInput("invalid provider call plan".to_owned()))?;
        if (!allow_bound_tools && !request.tools.is_empty())
            || correlation_id.trim().is_empty()
            || correlation_id.len() > 512
            || transfers.is_empty()
            || transfers.len() > MAXIMUM_PROVIDER_TRANSFERS
            || budget.provider_kind != provider_kind
            || budget.model != request.model
            || budget.reasoning_effort != request.reasoning_effort
        {
            return Err(AiError::InvalidInput(
                "invalid provider call plan".to_owned(),
            ));
        }
        let final_bytes = request
            .conservative_provider_egress_bytes(&provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let final_tokens = request
            .conservative_provider_egress_tokens(&provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let inference = transfers
            .iter_mut()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .ok_or_else(|| {
                AiError::InvalidInput("provider plan has no inference manifest".to_owned())
            })?;
        inference.estimated_bytes = final_bytes;
        inference.estimated_tokens = final_tokens;
        let mut manifest_hashes = BTreeSet::new();
        if transfers.iter().any(|manifest| {
            manifest.provider_kind != provider_kind.as_str()
                || manifest.model != request.model
                || manifest.session_id != Some(budget.session_id)
                || manifest.run_id != Some(budget.run_id)
                || manifest.scope != budget.scope
                || !manifest_hashes.insert(manifest.stable_hash())
        }) || transfers
            .iter()
            .filter(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .count()
            != 1
        {
            return Err(AiError::InvalidInput(
                "provider plan proofs are not exactly bound".to_owned(),
            ));
        }
        transfers.sort_by_key(|manifest| {
            usize::from(manifest.capability != AiEgressCapability::ModelInference)
        });
        Ok(Self {
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            tool_rule_bindings: Vec::new(),
            classified_native: false,
            capability_offering: None,
            native_reset_evidence: None,
            frozen_tool_surface_admission: false,
            task_context: None,
            replan_continuation: None,
            task_context_only: false,
            static_offering_reset_receipt: None,
        })
    }

    /// Whether this continuation was admitted against the per-turn share of a
    /// retained tool surface frozen at session registration.
    ///
    /// True only when the budget input-token estimate is below the whole sealed
    /// model-inference figure but covers that figure minus
    /// [`ModelRequest::conservative_provider_tool_surface_tokens`]. Such a plan
    /// can execute only through
    /// [`AiProviderCallExecutor::execute_with_provider_session`] with a provider
    /// whose [`crate::AiProvider::freezes_session_tool_surface`] is true; every
    /// other path refuses it with [`AiError::PreTransportBudgetDenied`] before
    /// reserving budget. The sealed manifest still authorizes the whole figure.
    pub fn admitted_on_frozen_tool_surface_share(&self) -> bool {
        self.frozen_tool_surface_admission
    }

    /// Returns the content-free final request requirement that was sealed into
    /// the model-inference manifest before any authorization occurs.
    ///
    /// # Errors
    ///
    /// Returns a local error if the retained request can no longer be
    /// projected exactly. An executor must treat this as unstarted.
    pub fn egress_requirement(&self) -> Result<AiProviderEgressRequirement, AiError> {
        let bytes = self
            .request
            .conservative_provider_egress_bytes(&self.provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let tokens = self
            .request
            .conservative_provider_egress_tokens(&self.provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let classifications = self
            .transfers
            .iter()
            .flat_map(|manifest| manifest.sources.iter().map(|source| source.classification))
            .collect();
        let source_references = self
            .transfers
            .iter()
            .flat_map(|manifest| {
                manifest
                    .sources
                    .iter()
                    .map(|source| (source.kind.clone(), source.reference.clone()))
            })
            .collect();
        Ok(AiProviderEgressRequirement {
            bytes,
            tokens,
            classifications,
            source_references,
        })
    }

    /// Creates an initial provider call exposing only explicitly enabled,
    /// registered, read-only application queries.
    ///
    /// The supplied policy set is a current configuration snapshot, not
    /// execution authorization. Each model-requested call is reauthorized with
    /// a fresh principal and then executed through the ordinary GraphQL
    /// resolver path.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for ordinary plan-binding failures,
    /// pre-populated continuation/tool-result input, and
    /// [`AiError::Forbidden`] unless every tool definition exactly matches an
    /// enabled read-only descriptor with no per-call approval requirement.
    pub fn new_with_tools(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        policy: &AiToolPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, crate::ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::InvalidInput(
                "initial provider tool plan is invalid".to_owned(),
            ));
        }
        Self::new_with_bound_tools(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            policy,
        )
    }

    /// Creates an initial provider call exposing target-approved generated queries.
    ///
    /// No per-capability [`AiToolPolicySet`] entry is required. The exact
    /// target/schema/semantic policy controls discovery, while fresh
    /// descriptor-driven policy and ordinary resolver authorization remain
    /// mandatory at execution.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless every definition is an exact registered
    /// generated query admitted by the target policy.
    pub fn new_with_generated_queries(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, crate::ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::InvalidInput(
                "initial generated-query provider plan is invalid".to_owned(),
            ));
        }
        Self::new_with_bound_generated_queries(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            targets,
        )
    }

    /// Creates an initial provider call exposing a closed mixture of static
    /// read descriptors and automatic generated query capabilities.
    ///
    /// Each offered definition is classified only by its unique registered
    /// [`crate::AiToolCatalog`] entry. Static descriptors must pass the exact
    /// [`AiToolPolicySet`], while generated queries must pass the exact target,
    /// finished-schema, and semantic-catalogue policy. A denial in either
    /// branch cannot fall through to the other branch. Registration and this
    /// policy snapshot remain discovery controls rather than execution
    /// authority; every actual call still rehydrates the principal and invokes
    /// ordinary resolver authorization.
    ///
    /// # Errors
    ///
    /// Returns a safe error for ordinary initial-plan binding failures or when
    /// any offered definition is not one uniquely registered, currently
    /// admitted read capability. Unknown, colliding, mutation, subscription,
    /// stale, disabled, or mismatched definitions fail closed.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_read_capabilities(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, crate::ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::InvalidInput(
                "initial read-capability provider plan is invalid".to_owned(),
            ));
        }
        Self::new_with_bound_read_capabilities(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            static_policy,
            generated_targets,
        )
    }

    /// Creates an initial turn with an explicit mixture of registered reads,
    /// automatic mutations, and supervised mutations. Static tools require
    /// exact policy entries; generated capabilities require current target
    /// policy. Host authorization may tighten an automatic call to one-shot
    /// approval after its actual arguments are known.
    ///
    /// # Errors
    ///
    /// Rejects unknown, stale, disabled, ambiguous, subscription or unsafe
    /// definitions and pre-populated continuation or tool-result input.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_classified_tools(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::Forbidden);
        }
        Self::new_with_bound_classified_tools(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            static_policy,
            generated_targets,
        )
    }

    /// Continues a classified turn using one opaque bounded, egress-authorized
    /// prior result set. Exact per-tool policy is checked again.
    ///
    /// # Errors
    ///
    /// Rejects malformed continuation bindings and any stale or unauthorized
    /// definition. Existing read-only constructors remain read-only.
    #[allow(clippy::too_many_arguments)]
    pub fn new_continuation_with_classified_tools(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        continuation: crate::AiAgentContinuation,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        transfers.extend(continuation.apply_with_transfers(&mut request)?);
        Self::new_with_bound_classified_tools(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            static_policy,
            generated_targets,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_bound_classified_tools(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty() {
            return Err(AiError::Forbidden);
        }
        let bindings = request
            .tools
            .iter()
            .map(|definition| {
                let (maturity, approval) = catalog.validate_classified_model_definition(
                    definition,
                    static_policy,
                    generated_targets,
                )?;
                Ok(AiPlanToolRuleBinding {
                    fingerprint: definition.fingerprint.clone(),
                    maturity,
                    approval,
                })
            })
            .collect::<Result<Vec<_>, AiError>>()?;
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        plan.classified_native = true;
        Ok(plan)
    }

    /// Creates an initial provider call that may expose explicitly enabled
    /// read-only queries and supervised one-shot application mutations.
    ///
    /// This constructor only controls model-visible discovery. Every mutation
    /// still requires a server-generated canonical preview, exact durable
    /// approval, fresh policy comparison, and ordinary resolver authorization
    /// before execution.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for ordinary plan-binding failures or
    /// pre-populated continuation/tool-result input, and
    /// [`AiError::Forbidden`] unless every definition exactly matches an
    /// enabled safe read or supervised one-shot mutation descriptor.
    pub fn new_with_supervised_tools(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        policy: &AiToolPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, crate::ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::InvalidInput(
                "initial supervised provider tool plan is invalid".to_owned(),
            ));
        }
        Self::new_with_bound_supervised_tools(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            policy,
        )
    }

    /// Creates an initial provider call exposing only generated mutations
    /// explicitly classified `Automatic` or `ApprovalRequired`.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed initial input, target-policy denial,
    /// a prohibited mutation, or a stale capability definition.
    pub fn new_with_classified_mutations(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, crate::ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::InvalidInput(
                "initial classified-mutation provider plan is invalid".to_owned(),
            ));
        }
        Self::new_with_bound_classified_mutations(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            targets,
        )
    }

    /// Creates an explicitly classified native call using one exact crate-owned delivery surface.
    ///
    /// Frozen discovery/describe/execute broker definitions remain read-only. Every other
    /// definition must match a currently enabled registered read or classified mutation.
    /// This admits discovery only; current runtime policy and resolver authorization still apply.
    ///
    /// # Errors
    /// Rejects client-deferred or swapped surfaces, unknown/stale definitions, denied policy, and initial continuations.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_classified_capability_surface(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        surface: &crate::AiCapabilityDeliverySurface,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::Forbidden);
        }
        Self::new_with_bound_capability_surface(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            surface,
            catalog,
            static_policy,
            generated_targets,
            true,
        )
    }

    /// Continues a classified native call with the exact current crate-owned delivery surface.
    ///
    /// The opaque continuation binds prior results and their egress proofs. Frozen broker
    /// definitions remain read-only, while static bootstrap mutations retain their exact policy.
    ///
    /// # Errors
    /// Rejects client-deferred surfaces, invalid continuations, swapped definitions, or denied current policy.
    #[allow(clippy::too_many_arguments)]
    pub fn new_continuation_with_classified_capability_surface(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        continuation: crate::AiAgentContinuation,
        surface: &crate::AiCapabilityDeliverySurface,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        let native_reset_evidence = continuation.native_reset_evidence.clone();
        let task_context = continuation.task_context.clone();
        let replan_continuation = Arc::new(continuation.clone());
        transfers.extend(continuation.apply_with_bound_task_context(&mut request)?);
        let mut plan = Self::new_with_bound_capability_surface(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            surface,
            catalog,
            static_policy,
            generated_targets,
            true,
        )?;
        plan.native_reset_evidence = native_reset_evidence;
        if let Some(context) = &task_context {
            // A fresh cursor has no historical source index. Carry the exact SDK-verified
            // completed native call into the whole inference proof, so its retained pixels
            // are reopened and checked against the atomic image quote before transport.
            let native_source = plan.native_reset_evidence.as_ref().and_then(|evidence| {
                plan.transfers
                    .iter()
                    .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
                    .flat_map(|manifest| &manifest.sources)
                    .find(|source| {
                        source.kind == "application_tool_result"
                            && source.reference.starts_with("v2:")
                            && crate::tool_media::source_call_hint(&source.reference)
                                == Some(evidence.tool_call_id)
                    })
                    .cloned()
            });
            let inference = plan
                .transfers
                .iter_mut()
                .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
                .ok_or(AiError::EgressDenied)?;
            inference.sources.extend(context.sources.iter().cloned());
            if let Some(source) = native_source
                && !inference.sources.contains(&source)
            {
                inference.sources.push(source);
            }
            if plan.budget.estimate.input_tokens < inference.estimated_tokens {
                // A retained session whose tool surface is frozen at registration sends the
                // surface once, never per turn. Admit such a continuation on its per-turn share
                // while the sealed manifest keeps the whole figure; the executor redeems this
                // only through a provider session whose adapter proves the frozen surface.
                let surface = plan
                    .request
                    .conservative_provider_tool_surface_tokens(&plan.provider_kind)
                    .map_err(|_| {
                        AiError::InvalidInput("invalid provider call projection".to_owned())
                    })?;
                plan.frozen_tool_surface_admission = task_context_budget_admission(
                    plan.budget.estimate.input_tokens,
                    inference.estimated_tokens,
                    surface,
                    plan.uses_provider_retained_continuation()
                        && plan.request.continuation.is_some(),
                )?;
            }
        }
        plan.task_context = task_context;
        plan.replan_continuation = Some(replan_continuation);
        Ok(plan)
    }

    /// Creates an initial provider call exposing exactly one crate-owned
    /// capability delivery surface.
    ///
    /// The surface is minted by
    /// [`crate::prepare_capability_delivery_surface`] and its fields are
    /// private, so a host cannot author, widen, rename, or re-fingerprint the
    /// offered definitions. Frozen broker definitions are crate-owned and need
    /// no catalogue entry; every other definition must still be one uniquely
    /// registered, currently admitted read capability.
    ///
    /// # Errors
    ///
    /// Returns a safe error for ordinary initial-plan binding failures, an
    /// offered set that differs from the crate-owned surface, or any unknown,
    /// colliding, disabled, stale, mutation, or subscription definition.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_capability_surface(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        surface: &crate::AiCapabilityDeliverySurface,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.continuation.is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, crate::ModelInputBlock::ToolResult { .. }))
        {
            return Err(AiError::InvalidInput(
                "initial capability-surface provider plan is invalid".to_owned(),
            ));
        }
        Self::new_with_bound_capability_surface(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            surface,
            catalog,
            static_policy,
            generated_targets,
            false,
        )
    }

    /// Creates a subsequent turn that retains one exact crate-owned capability
    /// delivery surface and installs one opaque bounded-loop continuation.
    ///
    /// A client-deferred run supplies the surface returned by the internal
    /// deferred-definition installer; every other mode supplies its unchanged
    /// initial surface.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed continuation bindings, an offered
    /// set that differs from the crate-owned surface, or any unknown,
    /// colliding, disabled, stale, mutation, or subscription definition.
    #[allow(clippy::too_many_arguments)]
    pub fn new_continuation_with_capability_surface(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        continuation: crate::AiAgentContinuation,
        surface: &crate::AiCapabilityDeliverySurface,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        let tool_transfers = continuation.apply_with_transfers(&mut request)?;
        transfers.extend(tool_transfers);
        Self::new_with_bound_capability_surface(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            surface,
            catalog,
            static_policy,
            generated_targets,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_bound_capability_surface(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        surface: &crate::AiCapabilityDeliverySurface,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
        classified: bool,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty()
            || request.tools.as_slice() != surface.tools()
            || (classified && surface.mode() == crate::AiCapabilityDeliveryMode::ClientDeferred)
        {
            return Err(AiError::Forbidden);
        }
        let bindings = request
            .tools
            .iter()
            .map(|definition| {
                let id = crate::AiToolId::parse(definition.tool_id.clone())?;
                let (maturity, approval) =
                    if crate::AiCapabilityBrokerOperation::from_tool_id(&id).is_some() {
                        // Exact surface equality above proves the crate-owned broker definition.
                        (ToolMaturity::ReadOnly, AiApprovalRule::None)
                    } else if classified {
                        catalog.validate_classified_model_definition(
                            definition,
                            static_policy,
                            generated_targets,
                        )?
                    } else {
                        catalog.validate_read_capability_model_definition(
                            definition,
                            static_policy,
                            generated_targets,
                        )?;
                        (ToolMaturity::ReadOnly, AiApprovalRule::None)
                    };
                Ok(AiPlanToolRuleBinding {
                    fingerprint: definition.fingerprint.clone(),
                    maturity,
                    approval,
                })
            })
            .collect::<Result<Vec<_>, AiError>>()?;
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        plan.classified_native = classified;
        plan.capability_offering = surface.freeze_offering()?;
        Ok(plan)
    }

    fn new_with_bound_tools(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        policy: &AiToolPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty() {
            return Err(AiError::InvalidInput(
                "provider tool plan has no tools".to_owned(),
            ));
        }
        for definition in &request.tools {
            catalog.validate_read_only_model_definition(definition, policy)?;
        }
        let bindings = request
            .tools
            .iter()
            .map(|definition| AiPlanToolRuleBinding {
                fingerprint: definition.fingerprint.clone(),
                maturity: ToolMaturity::ReadOnly,
                approval: AiApprovalRule::None,
            })
            .collect();
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        Ok(plan)
    }

    fn new_with_bound_generated_queries(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty() {
            return Err(AiError::InvalidInput(
                "generated-query provider plan has no tools".to_owned(),
            ));
        }
        for definition in &request.tools {
            catalog.validate_generated_query_model_definition(definition, targets)?;
        }
        let bindings = request
            .tools
            .iter()
            .map(|definition| AiPlanToolRuleBinding {
                fingerprint: definition.fingerprint.clone(),
                maturity: ToolMaturity::ReadOnly,
                approval: AiApprovalRule::None,
            })
            .collect();
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        Ok(plan)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_bound_read_capabilities(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty() {
            return Err(AiError::InvalidInput(
                "read-capability provider plan has no tools".to_owned(),
            ));
        }
        for definition in &request.tools {
            catalog.validate_read_capability_model_definition(
                definition,
                static_policy,
                generated_targets,
            )?;
        }
        let bindings = request
            .tools
            .iter()
            .map(|definition| AiPlanToolRuleBinding {
                fingerprint: definition.fingerprint.clone(),
                maturity: ToolMaturity::ReadOnly,
                approval: AiApprovalRule::None,
            })
            .collect();
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        Ok(plan)
    }

    fn new_with_bound_classified_mutations(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty() {
            return Err(AiError::InvalidInput(
                "classified-mutation provider plan has no tools".to_owned(),
            ));
        }
        let mut bindings = Vec::with_capacity(request.tools.len());
        for definition in &request.tools {
            let policy =
                catalog.validate_generated_mutation_model_definition(definition, targets)?;
            let (maturity, approval) = match policy {
                graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic => {
                    (ToolMaturity::AutonomousWrite, AiApprovalRule::None)
                }
                graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired => {
                    (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot)
                }
                graphql_orm::graphql::orm::AiMutationExecutionPolicy::Prohibited => {
                    return Err(AiError::Forbidden);
                }
            };
            bindings.push(AiPlanToolRuleBinding {
                fingerprint: definition.fingerprint.clone(),
                maturity,
                approval,
            });
        }
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        Ok(plan)
    }

    fn new_with_bound_supervised_tools(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        catalog: &crate::AiToolCatalog,
        policy: &AiToolPolicySet,
    ) -> Result<Self, AiError> {
        if request.tools.is_empty() {
            return Err(AiError::InvalidInput(
                "supervised provider tool plan has no tools".to_owned(),
            ));
        }
        let mut bindings = Vec::with_capacity(request.tools.len());
        for definition in &request.tools {
            catalog.validate_supervised_model_definition(definition, policy)?;
            let descriptor = catalog
                .descriptor(&crate::AiToolId::parse(definition.tool_id.clone())?)
                .ok_or(AiError::Forbidden)?;
            bindings.push(AiPlanToolRuleBinding {
                fingerprint: descriptor.fingerprint.clone(),
                maturity: descriptor.maturity,
                approval: descriptor.approval,
            });
        }
        let mut plan = Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            true,
        )?;
        plan.tool_rule_bindings = bindings;
        Ok(plan)
    }

    /// Creates a subsequent read-only tool turn from one exact bounded-loop
    /// continuation.
    ///
    /// The continuation installs either the previous response ID or exact
    /// bounded stateless history, plus matched tool-result blocks and their
    /// immutable exact egress manifests as one unit. The caller supplies a
    /// fresh model-inference manifest and budget request; every historical and
    /// current result transfer is freshly reauthorized and audited by the
    /// executor.
    ///
    /// # Errors
    ///
    /// Returns an error for a non-empty request input/continuation, ordinary
    /// plan-binding failures, too many transfers, or a stale/non-enabled tool
    /// definition.
    #[allow(clippy::too_many_arguments)]
    pub fn new_continuation_with_tools(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        continuation: crate::AiAgentContinuation,
        catalog: &crate::AiToolCatalog,
        policy: &AiToolPolicySet,
    ) -> Result<Self, AiError> {
        let tool_transfers = continuation.apply_with_transfers(&mut request)?;
        transfers.extend(tool_transfers);
        Self::new_with_bound_tools(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            policy,
        )
    }

    /// Creates a subsequent read-only turn that retains one exact mixed
    /// static/generated capability set and installs one opaque bounded-loop
    /// continuation.
    ///
    /// This is the continuation counterpart to
    /// [`Self::new_with_read_capabilities`]. The crate-owned continuation
    /// installs either the provider-retained response binding or the complete
    /// bounded stateless history and its exact tool-result transfers. Hosts do
    /// not construct result routes, replay messages, or capability kinds.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed continuation bindings, ordinary
    /// provider-plan failures, or any unknown, colliding, disabled, stale,
    /// mismatched, mutation, or subscription definition.
    #[allow(clippy::too_many_arguments)]
    pub fn new_continuation_with_read_capabilities(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        continuation: crate::AiAgentContinuation,
        catalog: &crate::AiToolCatalog,
        static_policy: &AiToolPolicySet,
        generated_targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<Self, AiError> {
        let tool_transfers = continuation.apply_with_transfers(&mut request)?;
        transfers.extend(tool_transfers);
        Self::new_with_bound_read_capabilities(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            static_policy,
            generated_targets,
        )
    }

    /// Creates a continuation turn retaining the exact supervised tool
    /// exposure policy while installing one bounded, egress-authorized prior
    /// result set.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed continuation bindings or any stale,
    /// disabled, non-read-only/non-supervised, or otherwise unsafe tool
    /// definition.
    #[allow(clippy::too_many_arguments)]
    pub fn new_supervised_continuation_with_tools(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
        continuation: crate::AiAgentContinuation,
        catalog: &crate::AiToolCatalog,
        policy: &AiToolPolicySet,
    ) -> Result<Self, AiError> {
        let tool_transfers = continuation.apply_with_transfers(&mut request)?;
        transfers.extend(tool_transfers);
        Self::new_with_bound_supervised_tools(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            catalog,
            policy,
        )
    }

    /// Exact application scope bound into the atomic budget request and every
    /// egress manifest for this turn.
    pub fn scope(&self) -> &crate::AiScope {
        &self.budget.scope
    }

    /// Server-authored audit correlation reference for this turn.
    pub fn correlation_id(&self) -> &str {
        &self.correlation_id
    }

    pub(crate) fn matches_provider_session_descriptor(
        &self,
        descriptor: &crate::AiProviderSessionDescriptor,
    ) -> bool {
        descriptor.provider_kind() == &self.provider_kind
            && descriptor.provider_model() == self.request.model
            && self.transfers.iter().any(|manifest| {
                manifest.capability == AiEgressCapability::ModelInference
                    && manifest.provider_profile_id == descriptor.provider_profile_id()
                    && manifest.provider_kind == self.provider_kind.as_str()
                    && manifest.model == self.request.model
            })
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn provider_kind_ref(&self) -> &ProviderKind {
        &self.provider_kind
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn request_ref(&self) -> &ModelRequest {
        &self.request
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn budget_request(&self) -> &AiBudgetReservationRequest {
        &self.budget
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn transfers(&self) -> &[AiEgressManifest] {
        &self.transfers
    }

    /// Returns whether this turn exposes at least one validated application
    /// tool definition.
    pub fn has_application_tools(&self) -> bool {
        !self.request.tools.is_empty()
    }

    pub(crate) fn offered_tools(&self) -> &[crate::ModelToolDefinition] {
        &self.request.tools
    }

    pub(crate) fn is_tool_free_initial(&self) -> bool {
        self.request.tools.is_empty()
            && self.request.builtin_tools.is_empty()
            && self.request.continuation.is_none()
            && !self
                .request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
    }

    pub(crate) fn is_dynamic_tool_initial(&self) -> bool {
        !self.request.tools.is_empty()
            && self.request.continuation.is_none()
            && self.request.continuation_mode == ModelContinuationMode::ProviderRetained
            && self.request.reasoning_summary.maximum_bytes().is_none()
            && self.request.output_schema.is_none()
            && !self.request.input.iter().any(|block| {
                matches!(
                    block,
                    ModelInputBlock::ToolResult { .. } | ModelInputBlock::Attachment { .. }
                )
            })
    }

    pub(crate) const fn allows_native_control(&self) -> bool {
        self.classified_native
    }

    pub(crate) fn has_classified_application_tools(&self) -> bool {
        !self.tool_rule_bindings.is_empty()
            && self.tool_rule_bindings.len() == self.request.tools.len()
            && self.tool_rule_bindings.iter().all(|binding| {
                matches!(
                    (binding.maturity, binding.approval),
                    (ToolMaturity::ReadOnly, AiApprovalRule::None)
                        | (ToolMaturity::AutonomousWrite, AiApprovalRule::None)
                        | (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot)
                )
            })
    }

    pub(crate) fn has_only_classified_mutations(&self) -> bool {
        !self.tool_rule_bindings.is_empty()
            && self.tool_rule_bindings.len() == self.request.tools.len()
            && self.tool_rule_bindings.iter().all(|binding| {
                matches!(
                    (binding.maturity, binding.approval),
                    (ToolMaturity::AutonomousWrite, AiApprovalRule::None)
                        | (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot)
                )
            })
    }

    pub(crate) fn classified_mutation_binding(
        &self,
        fingerprint: &str,
    ) -> Option<(ToolMaturity, AiApprovalRule)> {
        let mut matches = self
            .tool_rule_bindings
            .iter()
            .filter(|binding| binding.fingerprint == fingerprint);
        let binding = matches.next()?;
        matches
            .next()
            .is_none()
            .then_some((binding.maturity, binding.approval))
    }

    pub(crate) fn uses_provider_retained_continuation(&self) -> bool {
        self.request.continuation_mode == ModelContinuationMode::ProviderRetained
    }

    pub(crate) fn project_rule_usage(
        &self,
        resolution: &AiAgentRuleResolution,
        usage: AiRuleRunUsage,
        uses_byok: bool,
    ) -> Result<AiRuleRunUsage, AiError> {
        self.project_bound_rule_usage(resolution, usage, uses_byok, false)
    }

    /// Projects hierarchical rule usage for one supervised-compatible tool
    /// plan.
    ///
    /// This verifies every immutable plan-time tool binding against the exact
    /// current resolved rule set: safe reads must remain approval-free and
    /// supervised mutations must retain one-shot approval. It also checks the
    /// provider family/capabilities, disclosure ceiling, retention, BYOK, and
    /// estimated provider budget. The returned usage is planning evidence
    /// only and grants no provider, egress, budget, approval, or resolver
    /// authority.
    ///
    /// # Errors
    ///
    /// Returns a safe denial when the plan has no bound application tools, any
    /// tool/rule binding changed, provider constraints reject the request, or
    /// cumulative estimated usage exceeds current rules.
    pub fn project_supervised_rule_usage(
        &self,
        resolution: &AiAgentRuleResolution,
        usage: AiRuleRunUsage,
        uses_byok: bool,
    ) -> Result<AiRuleRunUsage, AiError> {
        if self.request.tools.is_empty() {
            return Err(AiError::Forbidden);
        }
        self.project_bound_rule_usage(resolution, usage, uses_byok, true)
    }

    /// Projects current hierarchical rules for an exact mixed classified plan.
    ///
    /// # Errors
    ///
    /// Rejects an unbound plan, changed per-tool maturity or approval rules,
    /// provider/egress constraints, or cumulative budget overflow. This grants
    /// no tool execution authority.
    pub fn project_classified_rule_usage(
        &self,
        resolution: &AiAgentRuleResolution,
        usage: AiRuleRunUsage,
        uses_byok: bool,
    ) -> Result<AiRuleRunUsage, AiError> {
        if !self.has_classified_application_tools() {
            return Err(AiError::Forbidden);
        }
        self.project_bound_rule_usage(resolution, usage, uses_byok, true)
    }

    fn project_bound_rule_usage(
        &self,
        resolution: &AiAgentRuleResolution,
        usage: AiRuleRunUsage,
        uses_byok: bool,
        allow_supervised: bool,
    ) -> Result<AiRuleRunUsage, AiError> {
        let rules = resolution.rules();
        if rules.target_scope() != self.scope()
            || self.request.maximum_output_tokens.unwrap_or(0) > self.budget.estimate.output_tokens
            || self.request.tools.len() != self.tool_rule_bindings.len()
            || self
                .request
                .tools
                .iter()
                .zip(&self.tool_rule_bindings)
                .any(|(tool, binding)| {
                    tool.fingerprint != binding.fingerprint
                        || match (binding.maturity, binding.approval) {
                            (ToolMaturity::ReadOnly, AiApprovalRule::None) => {
                                rules.constrain_tool(
                                    &binding.fingerprint,
                                    binding.maturity,
                                    binding.approval,
                                ) != Some(AiApprovalRule::None)
                            }
                            (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot)
                                if allow_supervised =>
                            {
                                rules.constrain_tool(
                                    &binding.fingerprint,
                                    binding.maturity,
                                    binding.approval,
                                ) != Some(AiApprovalRule::OneShot)
                            }
                            (ToolMaturity::AutonomousWrite, AiApprovalRule::None)
                                if allow_supervised =>
                            {
                                rules.constrain_tool(
                                    &binding.fingerprint,
                                    binding.maturity,
                                    binding.approval,
                                ) != Some(AiApprovalRule::None)
                            }
                            _ => true,
                        }
                })
        {
            return Err(AiError::Forbidden);
        }
        let mut capabilities = BTreeSet::from([AiRuleProviderCapability::Streaming]);
        for block in &self.request.input {
            if let ModelInputBlock::Attachment { mime, .. } = block {
                capabilities.insert(if mime.starts_with("image/") {
                    AiRuleProviderCapability::ImageInput
                } else {
                    AiRuleProviderCapability::FileInput
                });
            }
        }
        if !self.request.tools.is_empty() {
            capabilities.insert(AiRuleProviderCapability::CustomTools);
            // One advertised definition can still be selected more than once
            // in one provider turn. Requiring the parallel-call capability
            // here keeps the rule proof conservative without trusting the
            // provider to infer a single-call ceiling from definition count.
            capabilities.insert(AiRuleProviderCapability::ParallelToolCalls);
        }
        if self.request.output_schema.is_some() {
            capabilities.insert(AiRuleProviderCapability::StructuredOutput);
        }
        if self.request.reasoning_summary.maximum_bytes().is_some() {
            capabilities.insert(AiRuleProviderCapability::VisibleReasoningSummaries);
        }
        for builtin in &self.request.builtin_tools {
            capabilities.insert(match builtin {
                ModelBuiltinTool::WebSearch { .. } => AiRuleProviderCapability::WebSearch,
                ModelBuiltinTool::FileSearch { .. } => AiRuleProviderCapability::FileSearch,
                ModelBuiltinTool::CodeInterpreter => AiRuleProviderCapability::CodeExecution,
                ModelBuiltinTool::ImageGeneration => AiRuleProviderCapability::ImageGeneration,
            });
        }
        if self.request.continuation_mode == ModelContinuationMode::StatelessReplay {
            capabilities.insert(AiRuleProviderCapability::StatelessContinuation);
        }
        let uses_provider_retention = self
            .transfers
            .iter()
            .any(|manifest| manifest.retention != "none")
            || matches!(
                self.request.continuation.as_ref(),
                Some(ModelContinuation::ProviderResponse { .. })
            );
        if uses_provider_retention {
            capabilities.insert(AiRuleProviderCapability::ProviderRetainedContinuation);
        }
        let classification = self
            .transfers
            .iter()
            .map(AiEgressManifest::maximum_classification)
            .max()
            .unwrap_or(crate::DataClassification::Public);
        if !rules.permits_provider_request(
            &self.provider_kind,
            &capabilities,
            classification,
            uses_provider_retention,
            uses_byok,
        ) {
            return Err(AiError::EgressDenied);
        }
        let offers_web_search = self
            .request
            .builtin_tools
            .iter()
            .any(|tool| matches!(tool, ModelBuiltinTool::WebSearch { .. }));
        let projected_web_search_calls = if offers_web_search {
            self.request
                .maximum_builtin_tool_calls
                .ok_or(AiError::BudgetDenied)?
        } else {
            0
        };
        usage.projected_provider_with_web_searches(
            self.budget.estimate,
            projected_web_search_calls,
            resolution,
        )
    }

    pub(crate) fn is_continuation(&self) -> bool {
        self.request.continuation.is_some()
    }

    /// Replaces the planned continuation of a test plan.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_with_continuation(
        mut self,
        lease: &AiRunLease,
        continuation: ModelContinuation,
    ) -> Self {
        self.request.tools[0].parameters = serde_json::json!({
            "type": "object",
            "properties": {},
            "required": [],
            "additionalProperties": false,
        });
        self.request.continuation = Some(continuation);
        self.request.continuation_mode = ModelContinuationMode::StatelessReplay;
        let mut inference = Self::test_chat_plan(lease, self.budget.scope.clone())
            .transfers
            .remove(0);
        inference.model.clone_from(&self.request.model);
        let mut replay = inference.clone();
        replay.capability = AiEgressCapability::ToolResult;
        replay.sources = vec![crate::AiDataSourceRef {
            kind: "application_tool_result".to_owned(),
            reference: uuid::Uuid::new_v4().to_string(),
            classification: crate::DataClassification::Confidential,
            trust: crate::AiSourceTrust::ResolverResult,
        }];
        let mut current = replay.clone();
        current.sources[0].reference = uuid::Uuid::new_v4().to_string();
        self.transfers = vec![inference, replay, current];
        self
    }

    /// The planned continuation of a test plan.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_continuation(&self) -> Option<&ModelContinuation> {
        self.request.continuation.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn test_plan(lease: &AiRunLease, scope: crate::AiScope, continuation: bool) -> Self {
        let model = "coordinator-test-model".to_owned();
        Self {
            provider_kind: ProviderKind::OpenAi,
            request: ModelRequest {
                model: model.clone(),
                instructions: Vec::new(),
                input: continuation
                    .then(|| crate::ModelInputBlock::ToolResult {
                        call_id: "test-call".to_owned(),
                        tool_id: "test.read".to_owned(),
                        output: serde_json::json!({"test": true}),
                    })
                    .into_iter()
                    .collect(),
                continuation: continuation.then(|| ModelContinuation::ProviderResponse {
                    response_id: "test-previous-response".to_owned(),
                }),
                continuation_mode: crate::ModelContinuationMode::ProviderRetained,
                tools: vec![crate::ModelToolDefinition {
                    tool_id: "test.read".to_owned(),
                    provider_name: "test_read".to_owned(),
                    fingerprint: "test-fingerprint".to_owned(),
                    description: "Test read".to_owned(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "additionalProperties": false
                    }),
                    strict: true,
                    defer_loading: false,
                }],
                builtin_tools: Vec::new(),
                maximum_builtin_tool_calls: None,
                reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(64),
            },
            budget: AiBudgetReservationRequest {
                scope,
                session_id: lease.session_id(),
                run_id: lease.run_id(),
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: ProviderKind::OpenAi,
                model,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                pricing_policy_version: "test-pricing-v1".to_owned(),
                estimate: AiBudgetAmounts {
                    output_tokens: 64,
                    runs: 1,
                    ..AiBudgetAmounts::default()
                },
                idempotency_key: uuid::Uuid::new_v4().to_string(),
                expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
            },
            transfers: Vec::new(),
            correlation_id: uuid::Uuid::new_v4().to_string(),
            classified_native: false,
            capability_offering: None,
            native_reset_evidence: None,
            frozen_tool_surface_admission: false,
            task_context: None,
            replan_continuation: None,
            task_context_only: false,
            static_offering_reset_receipt: None,
            tool_rule_bindings: vec![AiPlanToolRuleBinding {
                fingerprint: "test-fingerprint".to_owned(),
                maturity: ToolMaturity::ReadOnly,
                approval: AiApprovalRule::None,
            }],
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_chat_plan(lease: &AiRunLease, scope: crate::AiScope) -> Self {
        let model = "coordinator-test-model".to_owned();
        let request = ModelRequest {
            model: model.clone(),
            instructions: vec!["Return one bounded chat response".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "test chat input".to_owned(),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: Vec::new(),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(64),
        };
        let budget = AiBudgetReservationRequest {
            scope: scope.clone(),
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: ProviderKind::OpenAi,
            model: model.clone(),
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            pricing_policy_version: "test-pricing-v1".to_owned(),
            estimate: AiBudgetAmounts {
                output_tokens: 64,
                runs: 1,
                ..AiBudgetAmounts::default()
            },
            idempotency_key: uuid::Uuid::new_v4().to_string(),
            expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
        };
        let manifest = AiEgressManifest {
            provider_profile_id: "coordinator-test-profile".to_owned(),
            provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
            model,
            destination: "coordinator-test-destination".to_owned(),
            destination_trust: crate::AiDestinationTrust::ManagedProvider,
            capability: AiEgressCapability::ModelInference,
            scope,
            session_id: Some(lease.session_id()),
            run_id: Some(lease.run_id()),
            sources: Vec::new(),
            estimated_bytes: request.conservative_egress_bytes(),
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: "coordinator_chat_test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "egress-v1".to_owned(),
            consent_reference: None,
        };
        Self::new(
            ProviderKind::OpenAi,
            request,
            budget,
            vec![manifest],
            uuid::Uuid::new_v4().to_string(),
        )
        .expect("coordinator chat test plan should validate")
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_builtin_plan(lease: &AiRunLease, scope: crate::AiScope) -> Self {
        let mut plan = Self::test_chat_plan(lease, scope);
        plan.request.builtin_tools = vec![ModelBuiltinTool::CodeInterpreter];
        plan.request.maximum_builtin_tool_calls = Some(1);
        plan
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_dynamic_builtin_plan(lease: &AiRunLease, scope: crate::AiScope) -> Self {
        let mut plan = Self::test_plan(lease, scope, false);
        plan.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
            domains: crate::ModelWebSearchDomainPolicy::PublicWeb,
        }];
        plan.request.maximum_builtin_tool_calls = Some(2);
        plan.budget.estimate.tool_units = 2;
        plan
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_chat_continuation_plan(lease: &AiRunLease, scope: crate::AiScope) -> Self {
        let mut plan = Self::test_chat_plan(lease, scope);
        plan.request.input = vec![ModelInputBlock::ToolResult {
            call_id: "previous-test-call".to_owned(),
            tool_id: "test.read".to_owned(),
            output: serde_json::json!({"test": true}),
        }];
        plan.request.continuation = Some(ModelContinuation::ProviderResponse {
            response_id: "previous-test-response".to_owned(),
        });
        plan
    }

    #[cfg(test)]
    pub(crate) fn test_supervised_plan(
        lease: &AiRunLease,
        scope: crate::AiScope,
        continuation: bool,
    ) -> Self {
        let mut plan = Self::test_plan(lease, scope, continuation);
        let definition = plan
            .request
            .tools
            .first_mut()
            .expect("coordinator test plan should contain one tool");
        definition.tool_id = "test.write".to_owned();
        definition.provider_name = "test_write".to_owned();
        definition.description = "Test supervised write".to_owned();
        if let Some(crate::ModelInputBlock::ToolResult { tool_id, .. }) =
            plan.request.input.first_mut()
        {
            *tool_id = "test.write".to_owned();
        }
        plan.tool_rule_bindings = vec![AiPlanToolRuleBinding {
            fingerprint: "test-fingerprint".to_owned(),
            maturity: ToolMaturity::SupervisedWrite,
            approval: AiApprovalRule::OneShot,
        }];
        plan
    }

    #[cfg(test)]
    pub(crate) fn test_automatic_mutation_plan(
        lease: &AiRunLease,
        scope: crate::AiScope,
        continuation: bool,
    ) -> Self {
        let mut plan = Self::test_supervised_plan(lease, scope, continuation);
        plan.tool_rule_bindings = vec![AiPlanToolRuleBinding {
            fingerprint: "test-fingerprint".to_owned(),
            maturity: ToolMaturity::AutonomousWrite,
            approval: AiApprovalRule::None,
        }];
        plan
    }
}

/// Exact custom application-tool request normalized from one provider turn.
///
/// Fields are private so callers cannot manufacture a provider-originated
/// request or swap its descriptor fingerprint before durable execution.
#[derive(Clone, Debug)]
pub struct AiProviderToolCall {
    call_id: String,
    tool_id: crate::AiToolId,
    provider_name: String,
    tool_fingerprint: String,
    arguments: serde_json::Value,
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
    session_id: crate::AiSessionId,
    run_id: crate::AiRunId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
    provider_kind: ProviderKind,
    provider_model: String,
    events: Vec<ProviderEvent>,
    usage: AiBudgetAmounts,
    cached_input_tokens: u64,
    builtin_usage: AiProviderBuiltinUsage,
    provider_response_id: Option<String>,
    budget_reservation_id: AiBudgetReservationId,
    previous_response_id: Option<String>,
    previous_continuation_reference: Option<String>,
    tool_calls: Vec<AiProviderToolCall>,
    request_snapshot: ModelRequest,
    model_inference_manifest: AiEgressManifest,
    replay_tool_transfers: Vec<AiEgressManifest>,
    interactive_tool_results: Vec<AiPersistedApplicationToolCall>,
    native_control_receipts: Vec<crate::AiNativeToolControlReceipt>,
    provider_session_claim: Option<crate::AiProviderSessionClaim>,
    static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
    /// Whether the dispatching provider declared that it retains responses
    /// (`ProviderCapabilities::provider_retained_continuation`; for OpenAI the
    /// `store` flag it sent). Read from the registered provider at dispatch.
    provider_retains_responses: bool,
}

/// Authoritative completed provider-hosted tool counts for one turn.
///
/// Counts come only from exact normalized start/completion pairs. They do not
/// count advertised, requested, started-only, or model-proposed tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AiProviderBuiltinUsage {
    web_search_calls: u64,
    file_search_calls: u64,
    code_interpreter_calls: u64,
    image_generation_calls: u64,
}

impl AiProviderBuiltinUsage {
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) const fn test_usage(
        web_search_calls: u64,
        file_search_calls: u64,
        code_interpreter_calls: u64,
        image_generation_calls: u64,
    ) -> Self {
        Self {
            web_search_calls,
            file_search_calls,
            code_interpreter_calls,
            image_generation_calls,
        }
    }

    /// Completed provider-hosted web-search calls.
    pub const fn web_search_calls(self) -> u64 {
        self.web_search_calls
    }

    /// Completed provider-hosted file-search calls.
    pub const fn file_search_calls(self) -> u64 {
        self.file_search_calls
    }

    /// Completed provider-hosted code-interpreter calls.
    pub const fn code_interpreter_calls(self) -> u64 {
        self.code_interpreter_calls
    }

    /// Completed provider-hosted image-generation calls.
    pub const fn image_generation_calls(self) -> u64 {
        self.image_generation_calls
    }

    /// Total completed provider-hosted calls across all supported kinds.
    pub const fn total_calls(self) -> u64 {
        self.web_search_calls
            .saturating_add(self.file_search_calls)
            .saturating_add(self.code_interpreter_calls)
            .saturating_add(self.image_generation_calls)
    }

    fn record(&mut self, kind: &str) -> Result<(), AiError> {
        let counter = match kind {
            "web_search" => &mut self.web_search_calls,
            "file_search" => &mut self.file_search_calls,
            "code_interpreter" => &mut self.code_interpreter_calls,
            "image_generation" => &mut self.image_generation_calls,
            _ => return Err(AiError::ProviderFailed),
        };
        *counter = counter.checked_add(1).ok_or(AiError::ProviderFailed)?;
        Ok(())
    }
}

/// Authoritative provider usage observation requiring deployment pricing/unit
/// settlement before budget commit.
#[derive(Clone, Debug)]
pub struct AiProviderUsageObservation {
    scope: AiScope,
    provider_kind: ProviderKind,
    model: String,
    pricing_policy_version: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    builtin_usage: AiProviderBuiltinUsage,
    tool_result_image_units: u64,
}

impl AiProviderUsageObservation {
    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn for_background_response(
        scope: AiScope,
        model: impl Into<String>,
        pricing_policy_version: impl Into<String>,
        usage: crate::ProviderBackgroundUsage,
    ) -> Self {
        Self {
            scope,
            provider_kind: ProviderKind::OpenAi,
            model: model.into(),
            pricing_policy_version: pricing_policy_version.into(),
            input_tokens: usage.input_tokens(),
            output_tokens: usage.output_tokens(),
            cached_input_tokens: usage.cached_input_tokens(),
            builtin_usage: AiProviderBuiltinUsage::default(),
            tool_result_image_units: 0,
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn test_observation(
        scope: AiScope,
        provider_kind: ProviderKind,
        model: impl Into<String>,
        pricing_policy_version: impl Into<String>,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
        builtin_usage: AiProviderBuiltinUsage,
    ) -> Self {
        Self {
            scope,
            provider_kind,
            model: model.into(),
            pricing_policy_version: pricing_policy_version.into(),
            input_tokens,
            output_tokens,
            cached_input_tokens,
            builtin_usage,
            tool_result_image_units: 0,
        }
    }

    /// Exact application scope bound to the provider budget reservation.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Provider family.
    pub fn provider_kind(&self) -> &ProviderKind {
        &self.provider_kind
    }

    /// Exact provider model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Immutable pricing catalog/policy version selected by the plan.
    pub fn pricing_policy_version(&self) -> &str {
        &self.pricing_policy_version
    }

    /// Provider-reported total input tokens.
    pub const fn input_tokens(&self) -> u64 {
        self.input_tokens
    }

    /// Provider-reported output tokens.
    pub const fn output_tokens(&self) -> u64 {
        self.output_tokens
    }

    /// Provider-reported cached input tokens.
    pub const fn cached_input_tokens(&self) -> u64 {
        self.cached_input_tokens
    }

    /// Authoritative completed provider-hosted tool counts.
    pub const fn builtin_usage(&self) -> AiProviderBuiltinUsage {
        self.builtin_usage
    }

    /// SDK-derived number of actual typed tool-result images handed to the reviewed transport.
    /// The completed-effect output and this count cannot be supplied by provider/model JSON.
    /// Settlement must include these image units; ambiguous transport retains the uncertain
    /// turn reservation and never releases them as unused or reports authoritative zero usage.
    pub const fn tool_result_image_units(&self) -> u64 {
        self.tool_result_image_units
    }
}

/// Deployment-owned immutable pricing and billable-unit settlement.
///
/// Implementations normally resolve the exact reviewed pricing version from a
/// local catalog. They must never fetch model-selected pricing or silently use
/// a newer rate. Errors occur after the transport boundary, so the reservation
/// remains uncertain until authoritative settlement succeeds.
#[async_trait]
pub trait AiProviderUsageAccounting: Send + Sync {
    /// Computes complete actual budget dimensions for an authoritative
    /// provider usage observation.
    ///
    /// Returned input/output tokens must exactly match the observation and
    /// `runs` must equal one. Cost, image, and tool units may exceed the
    /// estimate and are committed truthfully.
    ///
    /// # Errors
    ///
    /// Returns an error when the pricing version/model is unknown, units or
    /// cost cannot be determined authoritatively, or arithmetic overflows.
    async fn settle(
        &self,
        observation: &AiProviderUsageObservation,
    ) -> Result<AiBudgetAmounts, AiError>;
}

/// Durable callback outcome for an explicitly classified native turn.
///
/// A runtime control receipt states that no domain effect occurred and is never
/// interchangeable with a completed application result or an approval grant.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AiProviderDynamicToolOutcome {
    /// Ordinary protected resolver result or a durable safe application failure.
    Application(Box<AiPersistedApplicationToolCall>),
    /// Exact protected and egress-authorized runtime no-effect reply.
    NativeControl(Box<crate::AiNativeToolControlReceipt>),
}

impl AiProviderDynamicToolOutcome {
    fn lease(&self) -> &AiRunLease {
        match self {
            Self::Application(result) => result.lease(),
            Self::NativeControl(receipt) => receipt.lease(),
        }
    }

    fn model_input(&self) -> Option<&ModelInputBlock> {
        match self {
            Self::Application(result) => result.model_input(),
            Self::NativeControl(receipt) => Some(receipt.model_input()),
        }
    }
}

/// Coordinator-owned execution boundary for one provider-native in-flight
/// application-tool request.
///
/// Implementations must apply the same current rule, cancellation, registered
/// tool, resolver, disclosure, egress, and durable fencing checks as the
/// ordinary completed-turn tool loop. The provider adapter receives only the
/// authorized model input from the persisted application result or, with
/// explicit classified-native opt-in, an opaque framework control receipt.
/// A control receipt reports that the requested effect was not executed.
#[async_trait]
pub trait AiProviderDynamicToolExecution: Send + Sync {
    /// Owning retained result service for typed images and fresh source policy. The compatibility
    /// default prevents required-media effects before execution; this service never reruns effects.
    fn tool_result_source_service(&self) -> Option<&crate::OrmAiApplicationToolCallService> {
        None
    }
    /// Executes one exact normalized call from a still-active provider turn.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for stale authority, cancellation,
    /// execution, disclosure, egress, budget, or persistence failure.
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError>;

    /// Accounts for an admitted callback that will not enter execution, then
    /// persists its deterministic failure. Implementations must apply current
    /// rules, cancellation and per-run tool accounting before persistence.
    ///
    /// # Errors
    /// Returns a safe error for stale authority, budget, cancellation or failed persistence.
    async fn persist_unexecuted_dynamic_failure(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_dynamic_failure(lease, result, index, code)
            .await
    }

    /// Executes one callback with an explicit domain-result or no-effect control outcome.
    ///
    /// Existing implementations retain their ordinary application-result path.
    /// Control receipts are accepted only by explicitly classified native plans.
    ///
    /// # Errors
    ///
    /// Returns the same safe errors as ordinary dynamic execution; uncertain
    /// consequential outcomes must never be converted into retryable failures.
    async fn execute_dynamic_outcome(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiProviderDynamicToolOutcome, AiError> {
        self.execute_dynamic_tool(lease, provider_result, tool_call_index)
            .await
            .map(|result| AiProviderDynamicToolOutcome::Application(Box::new(result)))
    }

    /// Latest durable fence after a failed multi-stage callback, if preparation advanced it.
    ///
    /// This carries no result or retry authority. The responder uses it only to close the owner safely.
    async fn failed_callback_lease(&self) -> Option<AiRunLease> {
        None
    }

    /// Persists a deterministic failure for the exact normalized call through
    /// the same durable broker used by ordinary completed-turn execution.
    async fn persist_dynamic_failure(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _tool_call_index: usize,
        _code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        Err(AiError::InvalidConfiguration(
            "durable dynamic-tool failures are not implemented".to_owned(),
        ))
    }
}

struct DynamicToolResponder {
    runtime: Arc<AiRuntime>,
    maximum_image_units: u64,
    allocated_image_units: Mutex<u64>,
    allocated_image_bytes: Mutex<u64>,
    disclosed_image_units: Mutex<u64>,
    lease: Arc<Mutex<AiRunLease>>,
    execution: Arc<dyn AiProviderDynamicToolExecution>,
    session_id: crate::AiSessionId,
    run_id: crate::AiRunId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
    provider_kind: ProviderKind,
    provider_model: String,
    budget_reservation_id: AiBudgetReservationId,
    previous_response_id: Option<String>,
    previous_continuation_reference: Option<String>,
    request_snapshot: ModelRequest,
    model_inference_manifest: AiEgressManifest,
    maximum_tool_calls: usize,
    allows_native_control: bool,
    provider_session_claim: Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
    callbacks: Mutex<()>,
    calls: Mutex<Vec<AiProviderToolCall>>,
    results: Mutex<Vec<AiProviderDynamicToolOutcome>>,
    schema_rejections: Mutex<BTreeSet<String>>,
}

impl DynamicToolResponder {
    async fn results(&self) -> Vec<AiProviderDynamicToolOutcome> {
        self.results.lock().await.clone()
    }

    async fn has_persisted_schema_rejection(
        &self,
        call_id: &str,
        tool_id: &str,
        arguments: &serde_json::Value,
    ) -> bool {
        if !self.schema_rejections.lock().await.contains(call_id) {
            return false;
        }
        self.calls.lock().await.iter().any(|call| {
            call.call_id() == call_id
                && call.tool_id().as_str() == tool_id
                && call.arguments() == arguments
        })
    }

    async fn retain_failed_callback_lease(
        &self,
        lease: &mut AiRunLease,
    ) -> Result<(), ProviderError> {
        if let Some(renewed) = self.execution.failed_callback_lease().await {
            if renewed.run_id() != lease.run_id()
                || renewed.session_id() != lease.session_id()
                || renewed.attempt_id() != lease.attempt_id()
                || renewed.lease_generation() != lease.lease_generation()
                || renewed.worker_id() != lease.worker_id()
            {
                return Err(ProviderError::Rejected);
            }
            *lease = renewed;
        }
        Ok(())
    }
}

#[async_trait]
impl ProviderDynamicToolResponder for DynamicToolResponder {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        let tool_id = crate::AiToolId::parse(call.tool_id().to_owned())
            .map_err(|_| ProviderError::Rejected)?;
        heap_future(|| {
            self.respond_normalized(
                call.response_id().to_owned(),
                AiProviderToolCall {
                    call_id: call.call_id().to_owned(),
                    tool_id,
                    provider_name: call.provider_name().to_owned(),
                    tool_fingerprint: call.tool_fingerprint().to_owned(),
                    arguments: call.arguments().clone(),
                },
                false,
            )
        })
        .await
    }

    async fn authorize_delivery(
        &self,
        result: &ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        let _callback = self.callbacks.lock().await;
        let lease = self.lease.lock().await;
        let results = self.results.lock().await;
        let matches = results.iter().filter(|saved| matches!(saved.model_input(), Some(ModelInputBlock::ToolResult { call_id, tool_id, output }) if call_id == result.call_id() && tool_id == result.tool_id() && output == result.output())).collect::<Vec<_>>();
        let [saved] = matches.as_slice() else {
            return Err(ProviderError::Rejected);
        };
        let AiProviderDynamicToolOutcome::Application(application) = saved else {
            if result.images().is_empty() {
                return Ok(());
            }
            return Err(ProviderError::Rejected);
        };
        let manifest = application
            .egress_manifest()
            .ok_or(ProviderError::Rejected)?;
        let service = self.execution.tool_result_source_service();
        if let Some(service) = service {
            if !std::ptr::eq(self.runtime.as_ref(), service.runtime()) {
                return Err(ProviderError::Rejected);
            }
            service
                .validate_delivery_fence(&lease)
                .await
                .map_err(|_| ProviderError::Rejected)?;
            if manifest
                .sources
                .iter()
                .any(|source| source.reference.starts_with("v2:"))
            {
                let images = service
                    .authorize_tool_images(&lease, application.id(), manifest)
                    .await
                    .map_err(|_| ProviderError::Rejected)?;
                if images.len() != result.images().len()
                    || images.iter().zip(result.images()).any(|(fresh, prior)| {
                        fresh.reference() != prior.reference()
                            || fresh.resource() != prior.resource()
                            || fresh.bytes() != prior.bytes()
                    })
                {
                    return Err(ProviderError::Rejected);
                }
            } else if !result.images().is_empty() {
                return Err(ProviderError::Rejected);
            }
        } else if !result.images().is_empty() {
            return Err(ProviderError::Rejected);
        }
        if !manifest
            .sources
            .iter()
            .any(|source| source.reference.starts_with("v2:"))
        {
            self.runtime
                .authorize_egress(lease.principal_reference(), manifest)
                .await
                .map_err(|_| ProviderError::Rejected)?
                .authorize(manifest)
                .map_err(|_| ProviderError::Rejected)?;
        }
        Ok(())
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        self.respond_normalized(
            call.response_id().to_owned(),
            AiProviderToolCall {
                call_id: call.call_id().to_owned(),
                tool_id: crate::AiToolId::parse(call.tool_id().to_owned())
                    .map_err(|_| ProviderError::Rejected)?,
                provider_name: call.provider_name().to_owned(),
                tool_fingerprint: call.tool_fingerprint().to_owned(),
                arguments: call.rejected_arguments().clone(),
            },
            true,
        )
        .await
    }
}

impl DynamicToolResponder {
    async fn respond_normalized(
        &self,
        response_id: String,
        call: AiProviderToolCall,
        rejected_arguments: bool,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        // Preserve provider arrival order through admission, execution and
        // persistence even when an adapter offers concurrent callbacks.
        let _callback_order = self.callbacks.lock().await;
        let _definition = self
            .request_snapshot
            .tools
            .iter()
            .find(|definition| definition.tool_id == call.tool_id().as_str())
            .filter(|definition| {
                definition.provider_name == call.provider_name()
                    && definition.fingerprint == call.tool_fingerprint()
            })
            .ok_or(ProviderError::Rejected)?;
        let media_limits = self
            .runtime
            .tool_catalog()
            .descriptor(call.tool_id())
            .filter(|descriptor| descriptor.fingerprint == call.tool_fingerprint())
            .and_then(|descriptor| descriptor.result_media.as_ref())
            .map(|policy| policy.limits());
        let media_ceiling = media_limits.map_or(0, |limits| u64::from(limits.maximum_images()));
        let media_byte_ceiling = media_limits.map_or(0, |limits| limits.maximum_raw_bytes());
        // Reserve from the existing atomic uncertain turn reservation before any effect. Ordered
        // callbacks share one ceiling; duplicate call identities below never allocate twice.
        let (tool_call_index, tool_calls) = {
            let mut calls = self.calls.lock().await;
            if calls
                .iter()
                .any(|existing| existing.call_id() == call.call_id())
                || calls.len() >= self.maximum_tool_calls
            {
                return Err(ProviderError::Rejected);
            }
            calls.push(call.clone());
            (calls.len() - 1, calls.clone())
        };
        // Keep the exact lease snapshot locked across execution. The
        // coordinator heartbeat shares this mutex, so it cannot advance the
        // durable run row while the ordinary tool service is using an older
        // row-version/fence snapshot.
        let mut lease = self.lease.lock().await;
        let provisional = AiProviderCallResult {
            session_id: self.session_id,
            run_id: self.run_id,
            attempt_id: self.attempt_id,
            lease_generation: self.lease_generation,
            provider_kind: self.provider_kind.clone(),
            provider_model: self.provider_model.clone(),
            events: Vec::new(),
            usage: AiBudgetAmounts::default(),
            cached_input_tokens: 0,
            builtin_usage: AiProviderBuiltinUsage::default(),
            provider_response_id: Some(response_id),
            budget_reservation_id: self.budget_reservation_id,
            previous_response_id: self.previous_response_id.clone(),
            previous_continuation_reference: self.previous_continuation_reference.clone(),
            tool_calls,
            request_snapshot: self.request_snapshot.clone(),
            model_inference_manifest: self.model_inference_manifest.clone(),
            replay_tool_transfers: Vec::new(),
            interactive_tool_results: Vec::new(),
            native_control_receipts: Vec::new(),
            provider_session_claim: match &self.provider_session_claim {
                Some(claim) => Some(claim.lock().await.clone()),
                None => None,
            },
            static_offering_reset_receipt: None,
            provider_retains_responses: false,
        };
        let requires_source = self
            .runtime
            .tool_catalog()
            .descriptor(call.tool_id())
            .is_some_and(|descriptor| {
                descriptor.result_media.is_some()
                    || descriptor.maximum_classification >= crate::DataClassification::Restricted
            });
        // Reserve the final admitted callback for a durable no-execution
        // response. Do not reinterpret a failed persistence attempt as a
        // second failure result: its original outcome may be uncertain.
        let failure = if tool_call_index + 1 == self.maximum_tool_calls {
            Some(crate::AiApplicationToolFailureCode::ToolCallLimitReached)
        } else {
            rejected_arguments.then_some(crate::AiApplicationToolFailureCode::InvalidArguments)
        };
        if failure.is_none()
            && requires_source
            && !self
                .execution
                .tool_result_source_service()
                .is_some_and(|service| std::ptr::eq(self.runtime.as_ref(), service.runtime()))
        {
            return Err(ProviderError::Rejected);
        }
        if failure.is_none() && media_ceiling > 0 {
            if !self
                .execution
                .tool_result_source_service()
                .is_some_and(|service| std::ptr::eq(self.runtime.as_ref(), service.runtime()))
            {
                return Err(ProviderError::Rejected);
            }
            let mut allocated = self.allocated_image_units.lock().await;
            let next = allocated
                .checked_add(media_ceiling)
                .ok_or(ProviderError::BudgetDenied)?;
            if next > self.maximum_image_units {
                return Err(ProviderError::BudgetDenied);
            }
            let mut allocated_bytes = self.allocated_image_bytes.lock().await;
            let next_bytes = allocated_bytes
                .checked_add(media_byte_ceiling)
                .ok_or(ProviderError::BudgetDenied)?;
            if next_bytes > 16 * 1024 * 1024 {
                return Err(ProviderError::BudgetDenied);
            }
            *allocated = next;
            *allocated_bytes = next_bytes;
        }
        let persisted = if let Some(code) = failure {
            let persisted = crate::orm_support::heap_future(|| {
                self.execution.persist_unexecuted_dynamic_failure(
                    &lease,
                    &provisional,
                    tool_call_index,
                    code,
                )
            })
            .await;
            match persisted {
                Ok(persisted) => AiProviderDynamicToolOutcome::Application(Box::new(persisted)),
                Err(_) => {
                    crate::orm_support::heap_future(|| {
                        self.retain_failed_callback_lease(&mut lease)
                    })
                    .await?;
                    return Err(ProviderError::Rejected);
                }
            }
        } else {
            match crate::orm_support::heap_future(|| {
                self.execution
                    .execute_dynamic_outcome(&lease, &provisional, tool_call_index)
            })
            .await
            {
                Ok(persisted) => persisted,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.retain_failed_callback_lease(&mut lease)
                    })
                    .await?;
                    let Some(code) = classify_safe_application_tool_error(&error) else {
                        return Err(ProviderError::Rejected);
                    };
                    let persisted = crate::orm_support::heap_future(|| {
                        self.execution.persist_dynamic_failure(
                            &lease,
                            &provisional,
                            tool_call_index,
                            code,
                        )
                    })
                    .await;
                    match persisted {
                        Ok(persisted) => {
                            AiProviderDynamicToolOutcome::Application(Box::new(persisted))
                        }
                        Err(_) => {
                            crate::orm_support::heap_future(|| {
                                self.retain_failed_callback_lease(&mut lease)
                            })
                            .await?;
                            return Err(ProviderError::Rejected);
                        }
                    }
                }
            }
        };
        // Persistence may advance the run even when egress denies the result.
        // Retain that fence before rejecting disclosure so recovery can finish.
        *lease = persisted.lease().clone();
        if matches!(&persisted, AiProviderDynamicToolOutcome::NativeControl(_))
            && (!self.allows_native_control || self.provider_session_claim.is_none())
        {
            return Err(ProviderError::Rejected);
        }
        let output = match persisted.model_input() {
            Some(ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            }) if call_id == call.call_id() && tool_id == call.tool_id().as_str() => output.clone(),
            _ => return Err(ProviderError::Rejected),
        };
        let application_result = matches!(&persisted, AiProviderDynamicToolOutcome::Application(_));
        let images = if media_ceiling > 0 && failure.is_none() && application_result {
            let AiProviderDynamicToolOutcome::Application(application) = &persisted else {
                unreachable!()
            };
            self.execution
                .tool_result_source_service()
                .ok_or(ProviderError::Rejected)?
                .authorize_tool_images(
                    &lease,
                    application.id(),
                    application
                        .egress_manifest()
                        .ok_or(ProviderError::Rejected)?,
                )
                .await
                .map_err(|_| ProviderError::Rejected)?
        } else {
            Vec::new()
        };
        let actual_bytes = images
            .iter()
            .try_fold(0_u64, |sum, image| sum.checked_add(image.byte_count()))
            .ok_or(ProviderError::BudgetDenied)?;
        if actual_bytes > media_byte_ceiling {
            return Err(ProviderError::BudgetDenied);
        }
        let actual_images = u64::try_from(images.len()).map_err(|_| ProviderError::Rejected)?;
        if actual_images > media_ceiling {
            return Err(ProviderError::BudgetDenied);
        }
        // Capacity unused by an actual completed no-image result can be allocated to another
        // callback; ambiguous errors never reach this release and remain reserved/uncertain.
        if media_ceiling > 0 && failure.is_none() {
            let mut allocated = self.allocated_image_units.lock().await;
            *allocated = allocated
                .checked_sub(media_ceiling - actual_images)
                .ok_or(ProviderError::BudgetDenied)?;
            let mut allocated_bytes = self.allocated_image_bytes.lock().await;
            *allocated_bytes = allocated_bytes
                .checked_sub(media_byte_ceiling - actual_bytes)
                .ok_or(ProviderError::BudgetDenied)?;
            let mut disclosed = self.disclosed_image_units.lock().await;
            *disclosed = disclosed
                .checked_add(actual_images)
                .ok_or(ProviderError::BudgetDenied)?;
        }
        drop(lease);
        self.results.lock().await.push(persisted);
        if rejected_arguments {
            self.schema_rejections
                .lock()
                .await
                .insert(call.call_id().to_owned());
        }
        ProviderDynamicToolResult::persisted(
            call.call_id,
            call.tool_id.as_str().to_owned(),
            output,
        )?
        .with_images(images)
        .map(|result| {
            result
                .require_source_delivery(requires_source && failure.is_none() && application_result)
        })
    }
}

impl AiProviderCallResult {
    pub(crate) fn is_withheld_native_task_context(&self) -> bool {
        self.static_offering_reset_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.task_context_only)
    }

    pub(crate) fn proves_static_offering_reset_from(&self, expected: Option<&str>) -> bool {
        self.static_offering_reset_receipt
            .as_ref()
            .is_some_and(|receipt| {
                expected == Some(receipt.original_continuation_reference.as_str())
                    && self.previous_continuation_reference.is_none()
                    && receipt.session_id == self.session_id
                    && receipt.run_id == self.run_id
                    && receipt.attempt_id == self.attempt_id
                    && receipt.lease_generation == self.lease_generation
                    && receipt.cleanup_generation > 0
                    && crate::valid_sha256(&receipt.original_cursor_fingerprint)
                    && crate::valid_sha256(&receipt.replacement_cursor_fingerprint)
                    && receipt.original_cursor_fingerprint != receipt.replacement_cursor_fingerprint
                    && crate::valid_sha256(&receipt.offering_fingerprint)
                    && self
                        .provider_session_claim
                        .as_ref()
                        .is_some_and(|claim| claim.binding_id() == receipt.replacement_binding_id)
                    && crate::valid_sha256(&receipt.outcome_hash)
            })
    }
    pub(crate) fn checkpoint_value(&self) -> serde_json::Value {
        serde_json::json!({
            "formatVersion": 2,
            "sessionId": self.session_id.0,
            "runId": self.run_id.0,
            "attemptId": self.attempt_id,
            "leaseGeneration": self.lease_generation,
            "providerKind": self.provider_kind,
            "providerModel": self.provider_model,
            "reasoningEffort": self.request_snapshot.reasoning_effort,
            "events": self.events,
            "usage": self.usage,
            "cachedInputTokens": self.cached_input_tokens,
            "builtinUsage": self.builtin_usage,
            "providerResponseId": self.provider_response_id,
            "budgetReservationId": self.budget_reservation_id.0,
            "previousResponseId": self.previous_response_id,
            "toolCalls": self.tool_calls.iter().map(|call| serde_json::json!({
                "callId": call.call_id,
                "toolId": call.tool_id.as_str(),
                "providerName": call.provider_name,
                "toolFingerprint": call.tool_fingerprint,
                "arguments": call.arguments,
            })).collect::<Vec<_>>(),
        })
    }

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

    pub(crate) fn native_outcome_checkpoint_values(
        &self,
    ) -> Result<Vec<serde_json::Value>, AiError> {
        if self.tool_calls.len()
            != self.interactive_tool_results.len() + self.native_control_receipts.len()
        {
            return Err(AiError::Conflict);
        }
        let mut seen = BTreeSet::new();
        self.tool_calls.iter().enumerate().map(|(index, call)| {
            if !seen.insert(call.call_id()) { return Err(AiError::Conflict); }
            let applications = self.interactive_tool_results.iter().filter(|result| result.provider_call_id() == call.call_id()).collect::<Vec<_>>();
            let controls = self.native_control_receipts.iter().filter(|receipt| receipt.provider_call_id() == call.call_id()).collect::<Vec<_>>();
            let (id, input, manifest, kind, control_kind) = match (applications.as_slice(), controls.as_slice()) {
                ([result], []) => (result.id(), result.model_input().ok_or(AiError::EgressDenied)?, result.egress_manifest().ok_or(AiError::EgressDenied)?, "Application", None),
                ([], [receipt]) => (receipt.tool_call_id(), receipt.model_input(), receipt.egress_manifest(), "FrameworkControl", Some(receipt.kind())),
                _ => return Err(AiError::Conflict),
            };
            if !matches!(input, ModelInputBlock::ToolResult {call_id, tool_id, ..} if call_id == call.call_id() && tool_id == call.tool_id().as_str()) || manifest.capability != crate::AiEgressCapability::ToolResult {
                return Err(AiError::Conflict);
            }
            Ok(serde_json::json!({"formatVersion":1,"kind":kind,"callIndex":index,"providerCallId":call.call_id(),"toolCallId":id.0,"modelInput":input,"egressManifest":manifest,"controlKind":control_kind}))
        }).collect()
    }

    pub(crate) fn provider_session_claim(&self) -> Option<&crate::AiProviderSessionClaim> {
        self.provider_session_claim.as_ref()
    }

    #[allow(dead_code)]
    pub(crate) fn provider_session_wait_park_request(
        &self,
        lease: &AiRunLease,
        wait: crate::AiProviderSessionWaitIdentity,
        source_checkpoint_id: uuid::Uuid,
        source_checkpoint_fingerprint: impl Into<String>,
    ) -> Result<crate::AiProviderSessionWaitParkRequest, AiError> {
        let source_checkpoint_fingerprint = source_checkpoint_fingerprint.into();
        let claim = self
            .provider_session_claim
            .as_ref()
            .filter(|claim| {
                self.session_id == lease.session_id()
                    && self.run_id == lease.run_id()
                    && self.attempt_id == lease.attempt_id()
                    && self.lease_generation == lease.lease_generation()
                    && claim.session_id() == lease.session_id()
                    && claim.run_id() == lease.run_id()
                    && claim.attempt_id() == lease.attempt_id()
                    && claim.run_lease_generation() == lease.lease_generation()
            })
            .ok_or(AiError::Conflict)?;
        if source_checkpoint_id.is_nil()
            || !crate::valid_sha256(&source_checkpoint_fingerprint)
            || self.uses_stateless_continuation()
            || self.tool_calls.is_empty()
            || !self.interactive_tool_results.is_empty()
            || !self.native_control_receipts.is_empty()
        {
            return Err(AiError::Conflict);
        }
        let continuation = self.next_continuation()?;
        if !matches!(continuation, ModelContinuation::ProviderResponse { .. }) {
            return Err(AiError::Conflict);
        }
        let provider_result =
            serde_json::to_vec(&self.checkpoint_value()).map_err(|_| AiError::PersistenceFailed)?;
        let continuation =
            serde_json::to_vec(&continuation).map_err(|_| AiError::PersistenceFailed)?;
        let mut digest = Sha256::new();
        digest.update(b"graphql-orm-ai/provider-session-wait-continuation/v1\0");
        digest.update(source_checkpoint_id.as_bytes());
        digest.update(source_checkpoint_fingerprint.as_bytes());
        digest.update(claim.binding_id().as_bytes());
        digest.update(claim.binding_claim_generation().to_be_bytes());
        digest.update((provider_result.len() as u64).to_be_bytes());
        digest.update(provider_result);
        digest.update((continuation.len() as u64).to_be_bytes());
        digest.update(continuation);
        crate::AiProviderSessionWaitParkRequest::new(
            claim.clone(),
            wait,
            source_checkpoint_id,
            source_checkpoint_fingerprint,
            hex::encode(digest.finalize()),
        )
    }

    pub(crate) fn native_provider_session_wait_park_request(
        &self,
        lease: &AiRunLease,
        wait: crate::AiProviderSessionWaitIdentity,
        source_checkpoint_id: uuid::Uuid,
        source_checkpoint_fingerprint: impl Into<String>,
    ) -> Result<crate::AiProviderSessionWaitParkRequest, AiError> {
        if self
            .native_control_receipts
            .iter()
            .filter(|receipt| receipt.kind() == crate::AiNativeToolControlKind::ApprovalPending)
            .count()
            != 1
            || !self.completes_interactive_tool_calls()
        {
            return Err(AiError::Conflict);
        }
        let mut pending = self.clone();
        // The ordinary helper still checks exact retained claim/source/continuation.
        // Bind the complete ordered receipt transcript into the native source hash.
        pending.interactive_tool_results.clear();
        pending.native_control_receipts.clear();
        pending.provider_session_wait_park_request(
            lease,
            wait,
            source_checkpoint_id,
            source_checkpoint_fingerprint,
        )
    }

    pub(crate) fn provider_session_commit(
        &self,
        assistant_message_id: uuid::Uuid,
    ) -> Result<Option<crate::AiProviderSessionCommit>, AiError> {
        let Some(claim) = &self.provider_session_claim else {
            return Ok(None);
        };
        let through_message_sequence = claim
            .through_message_sequence()
            .checked_add(2)
            .ok_or(AiError::PersistenceFailed)?;
        let request =
            serde_json::to_vec(&self.request_snapshot).map_err(|_| AiError::PersistenceFailed)?;
        let events = serde_json::to_vec(&self.events).map_err(|_| AiError::PersistenceFailed)?;
        let tool_results = self.native_outcome_checkpoint_values()?;
        let tool_results =
            serde_json::to_vec(&tool_results).map_err(|_| AiError::PersistenceFailed)?;
        let mut digest = Sha256::new();
        digest.update(b"graphql-orm-ai/provider-session-transcript/v1\0");
        digest.update(claim.transcript_fingerprint().as_bytes());
        digest.update(self.session_id.0.as_bytes());
        digest.update(self.run_id.0.as_bytes());
        digest.update(assistant_message_id.as_bytes());
        digest.update(through_message_sequence.to_be_bytes());
        for value in [&request, &events, &tool_results] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
        crate::AiProviderSessionCommit::new(
            assistant_message_id,
            through_message_sequence,
            hex::encode(digest.finalize()),
        )
        .map(Some)
    }

    pub(crate) fn completes_interactive_tool_calls(&self) -> bool {
        self.native_outcome_checkpoint_values().is_ok()
    }

    /// Returns an explicit stateful continuation for a tool-requesting turn.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ProviderFailed`] unless the turn requested at least
    /// one tool and emitted a bounded provider response identifier.
    pub fn continuation(&self) -> Result<ModelContinuation, AiError> {
        if self.tool_calls.is_empty() {
            return Err(AiError::ProviderFailed);
        }
        let response_id = self
            .provider_response_id
            .clone()
            .ok_or(AiError::ProviderFailed)?;
        Ok(ModelContinuation::ProviderResponse { response_id })
    }

    /// The continuation for the next provider turn.
    ///
    /// Its replayed history holds entity-reference handles only. The request
    /// snapshot it is built from never held resolved data; the reduction is
    /// applied again here, at the one place history is built, so nothing but
    /// a handle can be checkpointed, parked or replayed. The next dispatch
    /// resolves the handles again.
    pub(crate) fn next_continuation(&self) -> Result<ModelContinuation, AiError> {
        let mut continuation = self.next_unredacted_continuation()?;
        crate::entity_references::redact_model_continuation(&mut continuation);
        Ok(continuation)
    }

    fn next_unredacted_continuation(&self) -> Result<ModelContinuation, AiError> {
        if self.tool_calls.is_empty() {
            return Err(AiError::ProviderFailed);
        }
        match self.request_snapshot.continuation_mode {
            ModelContinuationMode::ProviderRetained => self.continuation(),
            ModelContinuationMode::StatelessReplay => {
                let (instructions, mut messages) = match &self.request_snapshot.continuation {
                    None => {
                        if self.request_snapshot.input.is_empty()
                            || self.request_snapshot.input.iter().any(|block| {
                                !matches!(
                                    block,
                                    ModelInputBlock::Text { .. } | ModelInputBlock::Json { .. }
                                )
                            })
                        {
                            return Err(AiError::Conflict);
                        }
                        (
                            self.request_snapshot.instructions.clone(),
                            vec![ModelConversationMessage::User {
                                content: self.request_snapshot.input.clone(),
                            }],
                        )
                    }
                    Some(ModelContinuation::StatelessConversation {
                        instructions,
                        messages,
                    }) => {
                        let mut messages = messages.clone();
                        let calls = match messages.last() {
                            Some(ModelConversationMessage::Assistant { tool_calls, .. }) => {
                                tool_calls.clone()
                            }
                            _ => return Err(AiError::Conflict),
                        };
                        if calls.len() != self.request_snapshot.input.len() {
                            return Err(AiError::Conflict);
                        }
                        for (call, input) in calls.iter().zip(&self.request_snapshot.input) {
                            let ModelInputBlock::ToolResult {
                                call_id,
                                tool_id,
                                output,
                            } = input
                            else {
                                return Err(AiError::Conflict);
                            };
                            if call_id != &call.call_id || tool_id != &call.tool_id {
                                return Err(AiError::Conflict);
                            }
                            messages.push(ModelConversationMessage::Tool {
                                call_id: call_id.clone(),
                                tool_id: tool_id.clone(),
                                provider_name: call.provider_name.clone(),
                                output: output.clone(),
                            });
                        }
                        (instructions.clone(), messages)
                    }
                    Some(ModelContinuation::ProviderResponse { .. }) => {
                        return Err(AiError::Conflict);
                    }
                };
                let mut content = String::new();
                for event in &self.events {
                    if let ProviderEvent::TextDelta { text } = event {
                        content
                            .try_reserve(text.len())
                            .map_err(|_| AiError::PersistenceFailed)?;
                        content.push_str(text);
                    }
                }
                let tool_calls = self
                    .tool_calls
                    .iter()
                    .map(|call| ModelConversationToolCall {
                        call_id: call.call_id.clone(),
                        tool_id: call.tool_id.as_str().to_owned(),
                        provider_name: call.provider_name.clone(),
                        tool_fingerprint: call.tool_fingerprint.clone(),
                        arguments: call.arguments.clone(),
                    })
                    .collect();
                messages.push(ModelConversationMessage::Assistant {
                    content,
                    tool_calls,
                });
                Ok(ModelContinuation::StatelessConversation {
                    instructions,
                    messages,
                })
            }
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_test_provider_retains_responses(mut self, retains: bool) -> Self {
        self.provider_retains_responses = retains;
        self
    }

    #[cfg(test)]
    pub(crate) fn test_result(
        lease: &AiRunLease,
        previous_response_id: Option<String>,
        provider_response_id: &str,
        tool_calls: Vec<(&str, &str, serde_json::Value)>,
    ) -> Self {
        let tool_calls = tool_calls
            .into_iter()
            .map(|(call_id, tool_id, arguments)| AiProviderToolCall {
                call_id: call_id.to_owned(),
                tool_id: crate::AiToolId::parse(tool_id)
                    .expect("coordinator test tool ID should be valid"),
                provider_name: tool_id.replace('.', "_"),
                tool_fingerprint: "test-fingerprint".to_owned(),
                arguments,
            })
            .collect();
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: ProviderKind::OpenAi,
            provider_model: "coordinator-test-model".to_owned(),
            events: vec![
                ProviderEvent::TextDelta {
                    text: "test response".to_owned(),
                },
                ProviderEvent::Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some(provider_response_id.to_owned()),
                },
            ],
            usage: AiBudgetAmounts {
                input_tokens: 1,
                output_tokens: 1,
                runs: 1,
                ..AiBudgetAmounts::default()
            },
            cached_input_tokens: 0,
            builtin_usage: AiProviderBuiltinUsage::default(),
            provider_response_id: Some(provider_response_id.to_owned()),
            budget_reservation_id: AiBudgetReservationId::new(),
            previous_response_id: previous_response_id.clone(),
            previous_continuation_reference: previous_response_id.clone(),
            tool_calls,
            request_snapshot: ModelRequest {
                model: "coordinator-test-model".to_owned(),
                instructions: Vec::new(),
                input: previous_response_id
                    .as_ref()
                    .map(|_| ModelInputBlock::ToolResult {
                        call_id: "previous-test-call".to_owned(),
                        tool_id: "test.read".to_owned(),
                        output: serde_json::json!({"test": true}),
                    })
                    .into_iter()
                    .collect(),
                continuation: previous_response_id
                    .clone()
                    .map(|response_id| ModelContinuation::ProviderResponse { response_id }),
                continuation_mode: ModelContinuationMode::ProviderRetained,
                tools: Vec::new(),
                builtin_tools: Vec::new(),
                maximum_builtin_tool_calls: None,
                reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(64),
            },
            model_inference_manifest: test_model_inference_manifest(
                lease,
                "coordinator-test-model",
            ),
            replay_tool_transfers: Vec::new(),
            interactive_tool_results: Vec::new(),
            native_control_receipts: Vec::new(),
            provider_session_claim: None,
            static_offering_reset_receipt: None,
            provider_retains_responses: false,
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_with_interactive_tool_results(
        mut self,
        results: Vec<AiPersistedApplicationToolCall>,
    ) -> Self {
        self.interactive_tool_results = results;
        self
    }

    #[cfg(test)]
    pub(crate) fn test_with_provider_session_claim(
        mut self,
        claim: crate::AiProviderSessionClaim,
    ) -> Self {
        self.provider_session_claim = Some(claim);
        self
    }

    #[cfg(test)]
    pub(crate) fn test_with_tool_binding(
        mut self,
        tool_index: usize,
        provider_name: impl Into<String>,
        tool_fingerprint: impl Into<String>,
    ) -> Self {
        let call = self
            .tool_calls
            .get_mut(tool_index)
            .expect("test provider tool index should exist");
        call.provider_name = provider_name.into();
        call.tool_fingerprint = tool_fingerprint.into();
        self
    }

    /// Replaces the tool definitions the test provider turn was offered.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_with_offered_tools(
        mut self,
        tools: Vec<crate::ModelToolDefinition>,
    ) -> Self {
        self.request_snapshot.tools = tools;
        self
    }

    #[cfg(test)]
    pub(crate) fn test_with_budget_reservation(
        mut self,
        reservation_id: AiBudgetReservationId,
    ) -> Self {
        self.budget_reservation_id = reservation_id;
        self
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn test_ui_intent_result(
        lease: &AiRunLease,
        budget_reservation_id: AiBudgetReservationId,
        envelope: serde_json::Value,
    ) -> Self {
        let model = "ui-intent-test-model".to_owned();
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: ProviderKind::OpenAi,
            provider_model: model.clone(),
            events: vec![
                ProviderEvent::ResponseStarted {
                    response_id: Some("ui-intent-response".to_owned()),
                },
                ProviderEvent::TextDelta {
                    text: envelope.to_string(),
                },
                ProviderEvent::Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some("ui-intent-response".to_owned()),
                },
            ],
            usage: AiBudgetAmounts {
                input_tokens: 1,
                output_tokens: 1,
                runs: 1,
                ..AiBudgetAmounts::default()
            },
            cached_input_tokens: 0,
            builtin_usage: AiProviderBuiltinUsage::default(),
            provider_response_id: Some("ui-intent-response".to_owned()),
            budget_reservation_id,
            previous_response_id: None,
            previous_continuation_reference: None,
            tool_calls: Vec::new(),
            request_snapshot: ModelRequest {
                model,
                instructions: Vec::new(),
                input: Vec::new(),
                continuation: None,
                continuation_mode: ModelContinuationMode::StatelessReplay,
                tools: Vec::new(),
                builtin_tools: Vec::new(),
                maximum_builtin_tool_calls: None,
                reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(256),
            },
            model_inference_manifest: test_model_inference_manifest(lease, "ui-intent-test-model"),
            replay_tool_transfers: Vec::new(),
            interactive_tool_results: Vec::new(),
            native_control_receipts: Vec::new(),
            provider_session_claim: None,
            static_offering_reset_receipt: None,
            provider_retains_responses: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_context_compaction_result(
        lease: &AiRunLease,
        provider_kind: ProviderKind,
        request: ModelRequest,
        model_inference_manifest: AiEgressManifest,
        summary: impl Into<String>,
    ) -> Self {
        let provider_model = request.model.clone();
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind,
            provider_model,
            events: vec![
                ProviderEvent::ResponseStarted {
                    response_id: Some("context-compaction-test-response".to_owned()),
                },
                ProviderEvent::TextDelta {
                    text: summary.into(),
                },
                ProviderEvent::Usage {
                    input_tokens: 100,
                    output_tokens: 20,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some("context-compaction-test-response".to_owned()),
                },
            ],
            usage: AiBudgetAmounts {
                input_tokens: 100,
                output_tokens: 20,
                runs: 1,
                ..AiBudgetAmounts::default()
            },
            cached_input_tokens: 0,
            builtin_usage: AiProviderBuiltinUsage::default(),
            provider_response_id: Some("context-compaction-test-response".to_owned()),
            budget_reservation_id: AiBudgetReservationId::new(),
            previous_response_id: None,
            previous_continuation_reference: None,
            tool_calls: Vec::new(),
            request_snapshot: request,
            model_inference_manifest,
            replay_tool_transfers: Vec::new(),
            interactive_tool_results: Vec::new(),
            native_control_receipts: Vec::new(),
            provider_session_claim: None,
            static_offering_reset_receipt: None,
            provider_retains_responses: false,
        }
    }
}

#[cfg(test)]
fn test_model_inference_manifest(lease: &AiRunLease, model: &str) -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "test-profile".to_owned(),
        provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
        model: model.to_owned(),
        destination: "test-destination".to_owned(),
        destination_trust: crate::AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope {
            kind: "test".to_owned(),
            id: "test".to_owned(),
            tenant_id: None,
        },
        session_id: Some(lease.session_id()),
        run_id: Some(lease.run_id()),
        sources: Vec::new(),
        estimated_bytes: 0,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "test".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    }
}

// Preparation and active transport are separate polling phases. Keeping the
// completed preparation future off the active turn's stack also bounds nested
// native approval/coordinator polling in unoptimized host builds.
struct PreparedRetainedTurn {
    lease_state: Arc<Mutex<AiRunLease>>,
    plan: AiProviderCallPlan,
    session_plan: crate::AiProviderSessionTurnPlan,
    session_service: Arc<dyn crate::AiProviderSessionService>,
    dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    claim: crate::AiProviderSessionClaim,
    opened: crate::AiOpenedProviderSession,
    historical_image_units: u64,
}

struct CompletedRetainedTurn {
    outcome: Result<AiProviderCallResult, AiError>,
    lease_state: Arc<Mutex<AiRunLease>>,
    withheld_plan: AiProviderCallPlan,
    session_plan: crate::AiProviderSessionTurnPlan,
    session_service: Arc<dyn crate::AiProviderSessionService>,
    current_claim: crate::AiProviderSessionClaim,
}

enum RetainedTurnPreparation {
    Ready(Box<PreparedRetainedTurn>),
    Finished(Box<AiProviderCallResult>),
}

/// Security-ordered executor for one provider turn.
///
/// The executor requires a running fenced lease, freshly reauthorizes session
/// and scope access, reserves budget atomically, durably records every egress
/// decision, releases definitely unstarted calls, marks the reservation
/// uncertain only after the adapter reports possible dispatch, enforces
/// bounded normalized output, and commits authoritative usage. It
/// deliberately leaves run completion and transcript persistence to the next
/// fenced orchestration layer.
pub struct AiProviderCallExecutor {
    runtime: Arc<AiRuntime>,
    budget_service: Arc<dyn AiBudgetService>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    usage_accounting: Arc<dyn AiProviderUsageAccounting>,
    clock: Arc<dyn Clock>,
    limits: AiProviderCallLimits,
    live_delta_sink: Option<Arc<dyn AiLiveDeltaSink>>,
    provider_activity_sink: Option<Arc<dyn AiProviderActivitySink>>,
    live_delta_limits: AiLiveDeltaCoalescerLimits,
    attachment_resolver: Option<Arc<dyn AiProviderAttachmentResolver>>,
    attachment_limits: AiProviderAttachmentResolutionLimits,
    failure_diagnostic_sink: Option<Arc<dyn AiProviderFailureDiagnosticSink>>,
    tool_result_source_service: Option<Arc<crate::OrmAiApplicationToolCallService>>,
    static_offering_deletion: Option<Arc<dyn crate::AiProviderSessionDeletionService>>,
    compaction_selection: Option<Arc<dyn crate::AiRunExecutionSelectionReader>>,
}

// Transport fragment boundaries carry no semantic identity. Compact only
// adjacent matching deltas, never lifecycle events or distinct tool calls.
// Track the last serialized size so appending tiny fragments stays linear in
// incoming bytes instead of repeatedly serializing the growing retained text.
fn retain_provider_event(
    events: &mut Vec<ProviderEvent>,
    last_event_bytes: &mut usize,
    event: &ProviderEvent,
    event_bytes: usize,
    limits: AiProviderCallLimits,
) -> Result<(), AiError> {
    if event_bytes > limits.maximum_event_bytes {
        return Err(AiError::ProviderFailed);
    }
    let adjacent = match (events.last_mut(), event) {
        (Some(ProviderEvent::TextDelta { text: previous }), ProviderEvent::TextDelta { text })
        | (
            Some(ProviderEvent::ReasoningSummaryDelta { text: previous }),
            ProviderEvent::ReasoningSummaryDelta { text },
        ) => Some((previous, text)),
        (
            Some(ProviderEvent::ToolArgumentsDelta {
                call_id: previous_id,
                delta: previous,
            }),
            ProviderEvent::ToolArgumentsDelta { call_id, delta },
        ) if previous_id == call_id => Some((previous, delta)),
        _ => None,
    };
    if let Some((previous, delta)) = adjacent {
        // JSON string encoding is additive after removing its two quote bytes,
        // including escaped characters and multibyte UTF-8.
        let added_bytes = serde_json::to_vec(delta)
            .map_err(|_| AiError::ProviderFailed)?
            .len()
            .checked_sub(2)
            .ok_or(AiError::ProviderFailed)?;
        let merged_bytes = last_event_bytes
            .checked_add(added_bytes)
            .ok_or(AiError::ProviderFailed)?;
        if merged_bytes <= limits.maximum_event_bytes {
            previous.push_str(delta);
            *last_event_bytes = merged_bytes;
            return Ok(());
        }
    }
    if events.len() >= limits.maximum_events {
        return Err(AiError::ProviderFailed);
    }
    events.push(event.clone());
    *last_event_bytes = event_bytes;
    Ok(())
}

impl AiProviderCallExecutor {
    /// Creates a provider-turn executor.
    pub fn new(
        runtime: Arc<AiRuntime>,
        budget_service: Arc<dyn AiBudgetService>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        usage_accounting: Arc<dyn AiProviderUsageAccounting>,
        clock: Arc<dyn Clock>,
        limits: AiProviderCallLimits,
    ) -> Self {
        Self {
            runtime,
            budget_service,
            egress_audit,
            usage_accounting,
            clock,
            limits,
            live_delta_sink: None,
            provider_activity_sink: None,
            live_delta_limits: AiLiveDeltaCoalescerLimits::default(),
            attachment_resolver: None,
            attachment_limits: AiProviderAttachmentResolutionLimits::default(),
            failure_diagnostic_sink: None,
            tool_result_source_service: None,
            static_offering_deletion: None,
            compaction_selection: None,
        }
    }

    /// Installs the owning current protected-result loader for history and continuation.
    /// Required for source-specific allowances: a result UUID/JSON or a prior allow decision
    /// never substitutes for current protected origin/resource/grant checks.
    ///
    /// # Errors
    /// Returns a configuration error when the service belongs to a different runtime.
    pub fn with_tool_result_source_service(
        mut self,
        service: Arc<crate::OrmAiApplicationToolCallService>,
    ) -> Result<Self, AiError> {
        if !std::ptr::eq(self.runtime.as_ref(), service.runtime()) {
            return Err(AiError::InvalidConfiguration(
                "tool-result source service belongs to another runtime".into(),
            ));
        }
        self.tool_result_source_service = Some(service);
        Ok(self)
    }

    /// Installs the fenced selection reader required before context-compaction transport.
    ///
    /// The ORM reader checks that the live run and session still carry the same pin.
    /// Compaction requires a durable fence check from any custom reader.
    pub fn with_context_compaction_selection_reader(
        mut self,
        reader: Arc<dyn crate::AiRunExecutionSelectionReader>,
    ) -> Self {
        self.compaction_selection = Some(reader);
        self
    }

    /// Registers the owning exact deletion/absence adapter for static-offering resets.
    ///
    /// Defaults unavailable. The adapter receives only an SDK-derived exact old cursor; a
    /// successful deletion alone grants no rebind, egress, consent or effect authority.
    /// Cleanup ambiguity is recovery, and new input waits for the owning absence CAS.
    #[must_use]
    pub fn with_static_offering_reset_deletion_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionDeletionService>,
    ) -> Self {
        self.static_offering_deletion = Some(service);
        self
    }

    /// Enables content-free provider-failure operational diagnosis.
    ///
    /// The sink receives only a closed category. It cannot affect run state,
    /// authorize retry, or observe provider content, credentials, cursors, or
    /// application data.
    #[must_use]
    pub fn with_failure_diagnostic_sink(
        mut self,
        sink: Arc<dyn AiProviderFailureDiagnosticSink>,
    ) -> Self {
        self.failure_diagnostic_sink = Some(sink);
        self
    }

    fn record_provider_failure(&self, category: AiProviderFailureCategory) {
        if let Some(sink) = &self.failure_diagnostic_sink {
            sink.record(category);
        }
    }

    fn record_provider_error(&self, error: &ProviderError) {
        if let ProviderError::NewlyBoundTurnRejected(reason) = error
            && let Some(sink) = &self.failure_diagnostic_sink
        {
            sink.record_newly_bound_turn_rejection(*reason);
            return;
        }
        if let ProviderError::RetainedTurnRejected(reason) = error
            && let Some(sink) = &self.failure_diagnostic_sink
        {
            sink.record_retained_turn_rejection(*reason);
            return;
        }
        self.record_provider_failure(error.safe_category());
    }

    fn classify_dispatched_provider_error(&self, error: &ProviderError) -> AiError {
        self.record_provider_error(error);
        match error.safe_category() {
            AiProviderFailureCategory::ExecutionLimit => AiError::ProviderExecutionLimit,
            AiProviderFailureCategory::UsageIncomplete => AiError::ProviderUsageIncomplete,
            AiProviderFailureCategory::UsageInvalid => AiError::ProviderUsageInvalid,
            _ => AiError::ProviderFailed,
        }
    }

    /// Enables protected durable visible-delta persistence for this executor.
    ///
    /// Without a sink the provider result remains fully bounded and durable
    /// final output is unchanged, but no provisional session events are
    /// emitted. The sink never receives structured tool arguments or hidden
    /// reasoning.
    #[must_use]
    pub fn with_live_delta_sink(
        mut self,
        sink: Arc<dyn AiLiveDeltaSink>,
        limits: AiLiveDeltaCoalescerLimits,
    ) -> Self {
        self.live_delta_sink = Some(sink);
        self.provider_activity_sink = None;
        self.live_delta_limits = limits;
        self
    }

    /// Enables protected durable ordered provider activity persistence.
    ///
    /// This supersedes the legacy visible-delta sink for the executor and
    /// additionally records validated hosted-tool lifecycle and citation
    /// metadata in exact provider order. Raw provider frames, hosted-tool
    /// result bodies, application-tool arguments, and hidden reasoning are
    /// never passed to the sink.
    #[must_use]
    pub fn with_provider_activity_sink(
        mut self,
        sink: Arc<dyn AiProviderActivitySink>,
        limits: AiLiveDeltaCoalescerLimits,
    ) -> Self {
        self.provider_activity_sink = Some(sink);
        self.live_delta_sink = None;
        self.live_delta_limits = limits;
        self
    }

    /// Enables exact released-attachment reopening for provider inputs.
    ///
    /// Without this resolver every provider plan containing an attachment
    /// fails before the uncertain/transport boundary.
    #[must_use]
    pub fn with_attachment_resolver(
        mut self,
        resolver: Arc<dyn AiProviderAttachmentResolver>,
        limits: AiProviderAttachmentResolutionLimits,
    ) -> Self {
        self.attachment_resolver = Some(resolver);
        self.attachment_limits = limits;
        self
    }

    pub(crate) async fn interrupt_run(
        &self,
        lease: &AiRunLease,
    ) -> Result<crate::AiRunInterruptSettlement, AiError> {
        let binding = crate::AiProviderRunBinding::from_lease(lease)?;
        // Acknowledgement is not settlement. The aggregate carries only the two
        // provider-side legs — the interrupt was acknowledged, and the adapter
        // proved no unresolved dynamic tool call plus version-observed discard
        // of the interrupted partial turn. The caller owns the third leg and
        // must apply
        // `AiRunInterruptSettlement::with_durable_turn_evidence` before it
        // treats `retains_thread` as permission to keep a binding.
        self.runtime
            .interrupt_all_provider_runs_with_settlement(&binding)
            .await
            .map_err(|_| AiError::ProviderFailed)
    }

    pub(crate) async fn close_run(
        &self,
        lease: &AiRunLease,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<(), AiError> {
        let binding = crate::AiProviderRunBinding::from_lease(lease)?;
        self.runtime
            .close_all_provider_runs(&binding, reason)
            .await
            .map(|_| ())
            .map_err(|_| AiError::ProviderFailed)
    }

    /// Executes one exact provider turn for a current running lease.
    ///
    /// Provider/stream failures after the transport boundary intentionally
    /// leave the budget reservation `Uncertain`; expired-run reconciliation
    /// then moves the run to `RecoveryRequired` instead of replaying it.
    ///
    /// # Errors
    ///
    /// Fails closed for runtime readiness, stale/bad plan binding, current
    /// principal or access denial, budget denial, egress/audit denial, provider
    /// error, custom-tool output, missing completion/usage, output bounds, or
    /// reconciliation failure. Closed local preflight refusals return
    /// [`AiError::PreTransportProviderFailed`] only before reservation or after
    /// durable release, before transport. Budget transaction errors, unknown
    /// variants, and errors after possible dispatch retain uncertainty.
    pub async fn execute(
        &self,
        lease: &AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        heap_future(|| {
            self.execute_inner(
                Arc::new(Mutex::new(lease.clone())),
                plan,
                None,
                None,
                None,
                0,
            )
        })
        .await
    }

    /// Executes one provider turn whose application tools are answered by an
    /// explicit coordinator-owned in-flight bridge.
    ///
    /// This path is intended for reviewed provider-native synchronous tool
    /// protocols. It does not let the provider adapter execute a tool or
    /// receive application credentials, and it leaves all ordinary
    /// authorization, persistence, egress, and resolver checks to
    /// `execution`.
    ///
    /// # Errors
    ///
    /// In addition to the ordinary provider-turn errors, fails closed unless
    /// the request is a provider-retained initial turn with at least one exact
    /// registered application tool.
    pub async fn execute_with_dynamic_tools(
        &self,
        lease: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, AiError> {
        if plan.request.tools.is_empty()
            || plan.request.continuation.is_some()
            || plan.request.continuation_mode != ModelContinuationMode::ProviderRetained
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }
        heap_future(|| self.execute_inner(lease, plan, Some(execution), None, None, 0)).await
    }

    /// Executes through one exact durable provider-session binding.
    pub async fn execute_with_provider_session(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        // The complete retained lifecycle owns several mutually exclusive ORM/transport
        // paths. Keep that state on the heap rather than embedding it in each coordinator
        // continuation frame; native execution must work on the ordinary thread stack.
        let prepared = heap_future(|| {
            self.prepare_retained_provider_turn(
                lease_state,
                plan,
                session_plan,
                session_service,
                dynamic_execution,
            )
        })
        .await?;
        match prepared {
            RetainedTurnPreparation::Finished(result) => Ok(*result),
            RetainedTurnPreparation::Ready(prepared) => {
                let completed =
                    heap_future(|| self.execute_prepared_retained_turn(prepared)).await?;
                heap_future(|| self.finish_retained_turn(completed)).await
            }
        }
    }

    async fn prepare_retained_provider_turn(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        mut plan: AiProviderCallPlan,
        mut session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<RetainedTurnPreparation, AiError> {
        if let Some(offering) = &plan.capability_offering {
            offering
                .validate()
                .map_err(classify_unstarted_provider_error)?;
        }
        // A per-turn-share admission is redeemable only when the registered adapter freezes
        // its retained tool surface; refuse before any session claim or thread creation.
        if plan.frozen_tool_surface_admission
            && !self
                .runtime
                .provider_freezes_session_tool_surface(&plan.provider_kind)
        {
            return Err(AiError::PreTransportBudgetDenied);
        }
        if !plan.matches_provider_session_descriptor(session_plan.descriptor())
            || !plan.uses_provider_retained_continuation()
            || dynamic_execution.is_some()
                != (plan.is_dynamic_tool_initial()
                    || (plan.allows_native_control()
                        && plan.request.continuation.is_some()
                        && plan.request.reasoning_summary.maximum_bytes().is_none()
                        && plan.request.output_schema.is_none()
                        && plan.request.input.iter().all(|input| {
                            !matches!(
                                input,
                                ModelInputBlock::ToolResult { .. }
                                    | ModelInputBlock::Attachment { .. }
                            )
                        })))
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }
        let lease = lease_state.lock().await.clone();
        let binding = crate::AiProviderRunBinding::from_lease(&lease)
            .map_err(classify_unstarted_provider_error)?;
        if let Some(context) = &plan.task_context {
            self.tool_result_source_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)
                .map_err(classify_unstarted_provider_error)?
                .validate_task_continuation_context(&lease, &plan.budget.scope, context)
                .await
                .map_err(classify_unstarted_provider_error)?;
        }
        if let Some(evidence) = &plan.native_reset_evidence
            && plan.task_context.is_some()
        {
            session_plan.native_context = Some((evidence.clone(), plan.offering_fingerprint()));
        }
        let (mut claim, mut newly_bound_cursor) = match session_service
            .disposition_for_run(&lease, &session_plan)
            .await?
        {
            crate::AiProviderSessionRunDisposition::Resume(_) => (
                session_service
                    .claim_for_run(
                        &lease,
                        session_plan.descriptor(),
                        session_plan.transcript_fingerprint(),
                    )
                    .await?,
                None,
            ),
            crate::AiProviderSessionRunDisposition::Reclaimed(claim) => {
                if claim.session_id() != lease.session_id()
                    || claim.run_id() != lease.run_id()
                    || claim.attempt_id() != lease.attempt_id()
                    || claim.run_lease_generation() != lease.lease_generation()
                    || claim.descriptor() != session_plan.descriptor()
                    || claim.transcript_fingerprint() != session_plan.transcript_fingerprint()
                {
                    return Err(AiError::Conflict);
                }
                (*claim, None)
            }
            crate::AiProviderSessionRunDisposition::New => {
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        session_plan.descriptor().provider_kind(),
                        &binding,
                        session_plan.descriptor(),
                        &plan.request,
                    )
                })
                .await
                .map_err(|error| {
                    self.record_provider_failure(error.safe_category());
                    // Empty-session admission has not sent business input.
                    // Capacity refusal here proves a safe deferral; the
                    // same provider error during a turn remains uncertain.
                    if matches!(error, ProviderError::RateLimited) {
                        AiError::ProviderSessionDeferred
                    } else {
                        AiError::ProviderFailed
                    }
                })?;
                let request = crate::AiProviderSessionBindRequest::new(
                    session_plan.descriptor().clone(),
                    cursor.clone(),
                    session_plan.transcript_fingerprint(),
                    None,
                )?
                .with_installed_offering(plan.offering_fingerprint())?;
                match session_service.bind_for_run(&lease, request).await {
                    Ok(claim) => (claim, Some(cursor)),
                    Err(error) => {
                        let _ = crate::orm_support::heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                session_plan.descriptor().provider_kind(),
                                &binding,
                                session_plan.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        return Err(error);
                    }
                }
            }
            crate::AiProviderSessionRunDisposition::RebindAllowed(authorization) => {
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        session_plan.descriptor().provider_kind(),
                        &binding,
                        session_plan.descriptor(),
                        &plan.request,
                    )
                })
                .await
                .map_err(|error| {
                    self.record_provider_failure(error.safe_category());
                    // Empty-session admission has not sent business input.
                    // Capacity refusal here proves a safe deferral; the
                    // same provider error during a turn remains uncertain.
                    if matches!(error, ProviderError::RateLimited) {
                        AiError::ProviderSessionDeferred
                    } else {
                        AiError::ProviderFailed
                    }
                })?;
                let request = crate::AiProviderSessionBindRequest::new(
                    session_plan.descriptor().clone(),
                    cursor.clone(),
                    session_plan.transcript_fingerprint(),
                    None,
                )?
                .with_installed_offering(plan.offering_fingerprint())?;
                match session_service
                    .rebind_for_run(&lease, *authorization, request)
                    .await
                {
                    Ok(claim) => (claim, Some(cursor)),
                    Err(error) => {
                        self.record_provider_failure(
                            AiProviderFailureCategory::PersistenceFenceLoss,
                        );
                        let _ = crate::orm_support::heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                session_plan.descriptor().provider_kind(),
                                &binding,
                                session_plan.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        return Err(match error {
                            // No business input is sent before the empty
                            // provider session is durably rebound. Losing that
                            // persistence fence is therefore a safe deferral,
                            // not an uncertain provider turn.
                            AiError::Conflict => AiError::ProviderSessionDeferred,
                            other => other,
                        });
                    }
                }
            }
            crate::AiProviderSessionRunDisposition::Unavailable(
                crate::AiProviderSessionState::ParkedWait,
            ) => {
                let claim = session_service.reclaim_after_wait(&lease).await?;
                if claim.descriptor() != session_plan.descriptor()
                    || claim.transcript_fingerprint() != session_plan.transcript_fingerprint()
                {
                    let _ = session_service
                        .require_cleanup(&claim, "provider_session_wait_plan_changed")
                        .await;
                    return Err(AiError::ProviderSessionDeferred);
                }
                (claim, None)
            }
            crate::AiProviderSessionRunDisposition::Unavailable(
                crate::AiProviderSessionState::Deleted,
            ) if plan.capability_offering.is_some()
                && plan.native_reset_evidence.is_some()
                && plan.task_context.is_some() =>
            {
                let current = lease_state.lock().await;
                let (claim, cursor) = heap_future(|| {
                    self.reset_static_offering(
                        &current,
                        &mut plan,
                        &session_plan,
                        &session_service,
                        None,
                    )
                })
                .await?;
                (claim, Some(cursor))
            }
            crate::AiProviderSessionRunDisposition::Unavailable(_) => {
                // No provider request has been dispatched. Durable stores use
                // the disposition transaction to fence an incompatible active
                // binding into cleanup; transient claimed/parked states also
                // converge through retry/expiry rather than manufacturing an
                // uncertain provider turn.
                return Err(AiError::ProviderSessionDeferred);
            }
        };
        if plan.capability_offering.is_some() {
            let view = session_service
                .inspect_for_run(&lease)
                .await?
                .ok_or(AiError::Conflict)?;
            if view.installed_offering_fingerprint.as_deref()
                != Some(plan.offering_fingerprint().as_str())
            {
                // The shared lease lock keeps heartbeats from rotating the row fence while this
                // finite cleanup transition holds it; owner cancellation remains independently fenced.
                let current = lease_state.lock().await;
                let reset = heap_future(|| {
                    self.reset_static_offering(
                        &current,
                        &mut plan,
                        &session_plan,
                        &session_service,
                        Some(&claim),
                    )
                })
                .await;
                match reset {
                    Ok((fresh_claim, cursor)) => {
                        claim = fresh_claim;
                        newly_bound_cursor = Some(cursor);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        // A replacement thread has no retained prior history. Reopen only the SDK-owned
        // input/result projection against its actual new claim, after confirmed old cleanup.
        let history =
            heap_future(|| self.prepare_retained_tool_history(&lease, &mut plan, &claim)).await;
        let historical_image_units = match history {
            Ok(units) => units,
            Err(
                AiError::EgressDenied
                | AiError::ResultBudgetExceeded
                | AiError::ToolExecutionFailed
                | AiError::NotFound
                | AiError::Conflict,
            ) => {
                if plan.native_reset_evidence.is_some() && plan.task_context.is_some() {
                    return heap_future(|| {
                        self.execute_withheld_native_task_context(
                            lease_state,
                            plan,
                            &session_plan,
                            &session_service,
                            &claim,
                        )
                    })
                    .await
                    .map(|result| RetainedTurnPreparation::Finished(Box::new(result)));
                }
                session_service
                    .require_cleanup(&claim, "retained_tool_source_withheld")
                    .await?;
                let safe_plan =
                    heap_future(|| self.withheld_tool_history_plan(&lease, plan)).await?;
                return heap_future(|| {
                    self.execute_inner(lease_state, safe_plan, None, None, None, 0)
                })
                .await
                .map(|result| RetainedTurnPreparation::Finished(Box::new(result)));
            }
            Err(error) => return Err(error),
        };
        let opened = match session_service.open_for_run(&lease, &claim).await {
            Ok(opened) => opened,
            Err(error) => {
                self.record_provider_failure(AiProviderFailureCategory::PersistenceFenceLoss);
                if let Some(cursor) = &newly_bound_cursor {
                    let _ = crate::orm_support::heap_future(|| {
                        self.runtime.discard_empty_provider_session(
                            session_plan.descriptor().provider_kind(),
                            &binding,
                            session_plan.descriptor(),
                            cursor,
                        )
                    })
                    .await;
                }
                let _ = session_service
                    .require_cleanup(&claim, "provider_session_open_failed")
                    .await;
                return Err(error);
            }
        };
        let opened = if let Some(cursor) = &newly_bound_cursor {
            match opened.activate_newly_bound_empty(binding, cursor) {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = crate::orm_support::heap_future(|| {
                        self.runtime.discard_empty_provider_session(
                            session_plan.descriptor().provider_kind(),
                            &binding,
                            session_plan.descriptor(),
                            cursor,
                        )
                    })
                    .await;
                    let _ = session_service
                        .require_cleanup(&claim, "provider_session_activation_failed")
                        .await;
                    return Err(error);
                }
            }
        } else {
            opened
        };
        Ok(RetainedTurnPreparation::Ready(Box::new(
            PreparedRetainedTurn {
                lease_state,
                plan,
                session_plan,
                session_service,
                dynamic_execution,
                claim,
                opened,
                historical_image_units,
            },
        )))
    }

    async fn execute_prepared_retained_turn(
        &self,
        prepared: Box<PreparedRetainedTurn>,
    ) -> Result<CompletedRetainedTurn, AiError> {
        let PreparedRetainedTurn {
            lease_state,
            plan,
            session_plan,
            session_service,
            dynamic_execution,
            claim,
            opened,
            historical_image_units,
        } = *prepared;
        let shared_claim = Arc::new(Mutex::new(claim.clone()));
        let withheld_plan = plan.clone();
        // The retained turn stays live across claim renewals. Heap-pin its
        // state instead of embedding every ORM/transport branch in this frame.
        let mut turn = heap_future(|| {
            self.execute_inner(
                lease_state.clone(),
                plan,
                dynamic_execution,
                Some(opened),
                Some(shared_claim.clone()),
                historical_image_units,
            )
        });
        let mut current_claim = claim;
        let outcome = loop {
            let remaining = current_claim.claim_expires_at() - self.clock.now();
            let delay_seconds = (remaining.whole_seconds() / 2).clamp(1, 30);
            let delay = std::time::Duration::from_secs(
                u64::try_from(delay_seconds).map_err(|_| AiError::Conflict)?,
            );
            tokio::select! {
                result = &mut turn => break result,
                current_lease = lease_after_delay(&lease_state, delay) => {
                    let (renewal, completed_turn) = maintenance::poll_provider_during_maintenance(
                        turn.as_mut(),
                        session_service.heartbeat(&current_lease, &current_claim),
                    ).await;
                    current_claim = match renewal {
                        Ok(claim) => claim,
                        Err(error) => {
                            drop(current_lease);
                            let _ = self.interrupt_run(&lease_state.lock().await.clone()).await;
                            let _ = session_service
                                .require_cleanup(
                                    &current_claim,
                                    "provider_session_heartbeat_failed",
                                )
                                .await;
                            return Err(error);
                        }
                    };
                    *shared_claim.lock().await = current_claim.clone();
                    drop(current_lease);
                    if let Some(result) = completed_turn {
                        break result;
                    }
                }
            }
        };
        // The turn is complete. Drop its polling/construction frame before
        // any withheld-context cleanup or replacement session is attempted.
        Ok(CompletedRetainedTurn {
            outcome,
            lease_state,
            withheld_plan,
            session_plan,
            session_service,
            current_claim,
        })
    }

    async fn finish_retained_turn(
        &self,
        completed: CompletedRetainedTurn,
    ) -> Result<AiProviderCallResult, AiError> {
        let CompletedRetainedTurn {
            outcome,
            lease_state,
            withheld_plan,
            session_plan,
            session_service,
            current_claim,
        } = completed;
        match outcome {
            Ok(mut result) => {
                result.provider_session_claim = Some(current_claim);
                Ok(result)
            }
            Err(AiError::PreTransportToolSourceUnavailable) => {
                if withheld_plan.native_reset_evidence.is_some()
                    && withheld_plan.task_context.is_some()
                {
                    return heap_future(|| {
                        self.execute_withheld_native_task_context(
                            lease_state,
                            withheld_plan,
                            &session_plan,
                            &session_service,
                            &current_claim,
                        )
                    })
                    .await;
                }
                session_service
                    .require_cleanup(
                        &current_claim,
                        "retained_tool_source_withheld_before_dispatch",
                    )
                    .await?;
                let current_lease = lease_state.lock().await.clone();
                let safe_plan = crate::orm_support::heap_future(|| {
                    self.withheld_tool_history_plan(&current_lease, withheld_plan)
                })
                .await?;
                heap_future(|| self.execute_inner(lease_state, safe_plan, None, None, None, 0))
                    .await
            }
            Err(error @ AiError::PreTransportBudgetDenied) => {
                if withheld_plan.capability_offering.is_some()
                    && withheld_plan.native_reset_evidence.is_some()
                    && withheld_plan.task_context.is_some()
                {
                    let current = lease_state.lock().await;
                    // No provider input or native callback was admitted. Confirm absence of
                    // this exact empty thread before exposing a static subset retry.
                    heap_future(|| {
                        self.confirm_unstarted_static_offering_cleanup(
                            &current,
                            &withheld_plan,
                            &session_plan,
                            &session_service,
                            &current_claim,
                        )
                    })
                    .await
                    .map_err(|_| AiError::ProviderFailed)?;
                }
                Err(error)
            }
            Err(AiError::PreTransportProviderFailed) => {
                session_service
                    .require_cleanup(&current_claim, "provider_session_pre_transport_failure")
                    .await?;
                Err(AiError::ProviderSessionDeferred)
            }
            Err(error) => {
                let _ = session_service
                    .require_cleanup(&current_claim, "provider_session_turn_ambiguous")
                    .await;
                Err(error)
            }
        }
    }

    async fn execute_inner(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        mut plan: AiProviderCallPlan,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
        provider_session: Option<crate::AiOpenedProviderSession>,
        native_session_claim: Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
        historical_image_units: u64,
    ) -> Result<AiProviderCallResult, AiError> {
        if let Some(offering) = &plan.capability_offering {
            offering
                .validate()
                .map_err(classify_unstarted_provider_error)?;
        }
        // Everything this call clones, snapshots, hashes or returns is built
        // from handles. Resolved reference data exists only in the dispatch
        // value built immediately before transport, below.
        crate::withhold_request_entity_references(&mut plan.request);
        // Without a bound retained session the whole surface may travel with this turn, so a
        // per-turn-share admission is refused here, before any reservation or transport.
        if plan.frozen_tool_surface_admission
            && (provider_session.is_none()
                || !self
                    .runtime
                    .provider_freezes_session_tool_surface(&plan.provider_kind))
        {
            return Err(AiError::PreTransportBudgetDenied);
        }
        let lease = lease_state.lock().await.clone();
        if let Some(context) = &plan.task_context {
            self.tool_result_source_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)
                .map_err(classify_unstarted_provider_error)?
                .validate_task_continuation_context(&lease, &plan.budget.scope, context)
                .await
                .map_err(classify_unstarted_provider_error)?;
        }
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), &lease)
            || lease.state() != AiRunState::Running
            || plan.budget.session_id != lease.session_id()
            || plan.budget.run_id != lease.run_id()
            || plan.budget.attempt_id != lease.attempt_id()
            || plan.budget.lease_generation != lease.lease_generation()
            || plan
                .request
                .maximum_builtin_tool_calls
                .is_some_and(|calls| calls > self.limits.maximum_builtin_tool_calls as u64)
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }

        let principal = heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await
        .map_err(classify_unstarted_provider_error)?;
        let scope_access = crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_scope(
                principal.principal(),
                &plan.budget.scope,
                AiSessionAction::Write,
            )
        })
        .await;
        let session_access = crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
        })
        .await;
        if !scope_access.is_allowed() || !session_access.is_allowed() {
            return Err(classify_unstarted_provider_error(AiError::Forbidden));
        }

        let reservation = match crate::orm_support::heap_future(|| {
            self.budget_service.reserve(&principal, plan.budget.clone())
        })
        .await
        {
            Ok(reservation) => reservation,
            Err(AiError::BudgetDenied) => return Err(AiError::PreTransportBudgetDenied),
            Err(error) => return Err(error),
        };
        let authorized_budget = match reservation.authorize_provider_call_with_reasoning_effort(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            &plan.provider_kind,
            &plan.request.model,
            plan.request.reasoning_effort,
            plan.request.maximum_output_tokens.unwrap_or(0),
            plan.request.maximum_builtin_tool_calls(),
            self.clock.now(),
        ) {
            Ok(authorized) => authorized,
            Err(_) => {
                // The reservation exists but nothing was dispatched, so this is
                // a provable release rather than capacity that would sit in the
                // reserved column until its policy period rolled.
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportBudgetDenied);
            }
        };

        let (mut context, historical_image_bytes, effective_transfers) = match heap_future(|| {
            self.authorize_and_audit_transfers(
                &lease,
                &plan,
                authorized_budget,
                native_session_claim.as_ref(),
            )
        })
        .await
        {
            Ok(context) => context,
            Err(error) => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(error));
            }
        };

        plan.transfers = effective_transfers;
        // A fresh cursor has no old history rows, but the exact retained native outcome
        // can still disclose its current authorized pixels. Allocation and settlement use
        // the actual admitted typed transport, never just the old-cursor preflight count.
        let actual_image_units = u64::try_from(context.retained_tool_result_images().len())
            .map_err(|_| AiError::EgressDenied)?;
        if actual_image_units < historical_image_units {
            crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                .await?;
            return Err(AiError::PreTransportToolSourceUnavailable);
        }
        let historical_image_units = actual_image_units;

        let mut current = match heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await
        {
            Ok(current) => current,
            Err(error) => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(error));
            }
        };
        if !crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_scope(
                current.principal(),
                &plan.budget.scope,
                AiSessionAction::Write,
            )
        })
        .await
        .is_allowed()
            || !crate::orm_support::heap_future(|| {
                self.runtime.access_policy().can_access_session(
                    current.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
            })
            .await
            .is_allowed()
        {
            crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                .await?;
            return Err(classify_unstarted_provider_error(AiError::Forbidden));
        }
        if plan
            .request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        {
            let Some(resolver) = &self.attachment_resolver else {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportProviderFailed);
            };
            let resolved = match heap_future(|| {
                self.resolve_provider_attachments(
                    resolver.as_ref(),
                    &current,
                    &lease,
                    &plan.budget.scope,
                    &plan.request,
                )
            })
            .await
            {
                Ok(resolved) => resolved,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            context = match context.with_resolved_attachments(&plan.request, resolved) {
                Ok(context) => context,
                Err(_) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(
                        AiError::ReauthorizationFailed,
                    ));
                }
            };
            current = match heap_future(|| {
                self.runtime
                    .resolve_current_principal(lease.principal_reference())
            })
            .await
            {
                Ok(current) => current,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            if !crate::orm_support::heap_future(|| {
                self.runtime.access_policy().can_access_scope(
                    current.principal(),
                    &plan.budget.scope,
                    AiSessionAction::Write,
                )
            })
            .await
            .is_allowed()
                || !crate::orm_support::heap_future(|| {
                    self.runtime.access_policy().can_access_session(
                        current.principal(),
                        lease.session_id(),
                        AiSessionAction::Write,
                    )
                })
                .await
                .is_allowed()
            {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(AiError::Forbidden));
            }
        }
        if let Some(provider_session) = provider_session {
            context = match context.with_provider_session(provider_session) {
                Ok(context) => context,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
        }
        if let Some(receipt) = &plan.static_offering_reset_receipt {
            context = match context.with_static_offering_reset_receipt(receipt.clone()) {
                Ok(context) => context,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
        }
        if plan.task_context.is_some()
            || plan.transfers.iter().any(|manifest| {
                manifest.sources.iter().any(|source| {
                    source.kind == "application_tool_result" && source.reference.starts_with("v2:")
                })
            })
        {
            let delivery = match self
                .tool_result_source_service
                .as_ref()
                .ok_or(AiError::EgressDenied)
                .and_then(|service| {
                    ToolSourceDelivery::new(
                        service.clone(),
                        lease_state.clone(),
                        &plan.transfers,
                        reservation.reserved().image_units,
                        plan.task_context.clone(),
                    )
                }) {
                Ok(delivery) => delivery,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            context = context.with_tool_source_delivery(delivery);
        }
        let provider_model = plan.request.model.clone();
        let live_scope = plan.budget.scope.clone();
        let live_correlation_id = plan.correlation_id.clone();
        let live_provider_kind = plan.provider_kind.clone();
        let offered_builtin_kinds = plan
            .request
            .builtin_tools
            .iter()
            .map(|builtin| match builtin {
                ModelBuiltinTool::WebSearch { .. } => "web_search",
                ModelBuiltinTool::FileSearch { .. } => "file_search",
                ModelBuiltinTool::CodeInterpreter => "code_interpreter",
                ModelBuiltinTool::ImageGeneration => "image_generation",
            })
            .collect::<BTreeSet<_>>();
        let maximum_normalized_builtin_tool_calls = plan
            .request
            .maximum_builtin_tool_calls
            .and_then(|calls| usize::try_from(calls).ok())
            .unwrap_or(self.limits.maximum_builtin_tool_calls);
        let request_snapshot = plan.request.clone();
        let model_inference_manifest = match plan
            .transfers
            .iter()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .cloned()
        {
            Some(manifest) => manifest,
            None => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(AiError::EgressDenied));
            }
        };
        let previous_response_id =
            plan.request
                .continuation
                .as_ref()
                .and_then(|continuation| match continuation {
                    ModelContinuation::ProviderResponse { response_id } => {
                        Some(response_id.clone())
                    }
                    ModelContinuation::StatelessConversation { .. } => None,
                });
        let previous_continuation_reference = plan
            .request
            .continuation
            .as_ref()
            .and_then(|continuation| continuation.chain_reference(&plan.request.input));
        let replay_tool_transfers = plan
            .transfers
            .iter()
            .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
            .cloned()
            .collect::<Vec<_>>();
        let offered_tools = plan
            .request
            .tools
            .iter()
            .map(|tool| {
                (
                    tool.tool_id.clone(),
                    crate::provider::ModelToolOffer::new(tool.clone()),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let dynamic_responder = dynamic_execution.map(|execution| {
            Arc::new(DynamicToolResponder {
                runtime: self.runtime.clone(),
                maximum_image_units: reservation.reserved().image_units.min(4),
                // Ordinary attachment transport consumes the same finite complete-turn media
                // capacity. Only SDK-derived tool images enter tool-result usage settlement.
                allocated_image_units: Mutex::new(
                    historical_image_units + ordinary_attachment_count(&request_snapshot),
                ),
                allocated_image_bytes: Mutex::new(
                    historical_image_bytes
                        .saturating_add(ordinary_attachment_bytes(&request_snapshot)),
                ),
                disclosed_image_units: Mutex::new(historical_image_units),
                lease: lease_state.clone(),
                execution,
                session_id: lease.session_id(),
                run_id: lease.run_id(),
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: plan.provider_kind.clone(),
                provider_model: provider_model.clone(),
                budget_reservation_id: reservation.id(),
                previous_response_id: previous_response_id.clone(),
                previous_continuation_reference: previous_continuation_reference.clone(),
                request_snapshot: request_snapshot.clone(),
                model_inference_manifest: model_inference_manifest.clone(),
                maximum_tool_calls: self.limits.maximum_tool_calls,
                allows_native_control: plan.allows_native_control(),
                provider_session_claim: native_session_claim.clone(),
                callbacks: Mutex::new(()),
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(Vec::new()),
                schema_rejections: Mutex::new(BTreeSet::new()),
            })
        });
        // The single dispatch step. Every path that sends a provider request
        // from this executor passes here: a first call, a retry, a tool
        // continuation, a resumed or recovered run, streaming, dynamic tools
        // and provider sessions. The plan holds handles; each one is resolved
        // now, through the host hook, for the principal rehydrated above. The
        // resolved value is not `Clone`, is moved into the adapter and is
        // dropped when the call ends, so no earlier resolution can be sent.
        let dispatch_request = heap_future(|| {
            self.runtime.resolve_dispatch_request(
                current.principal(),
                &plan.budget.scope,
                plan.request,
            )
        })
        .await;
        if model_inference_manifest.purpose == crate::provider::CONTEXT_COMPACTION_PURPOSE {
            let admission = async {
                let reader = self
                    .compaction_selection
                    .as_ref()
                    .ok_or(AiError::SessionExecutionUnavailable)?;
                let selection = reader.selection_for_run(&lease).await?;
                let provider = crate::orm_support::heap_future(|| {
                    self.runtime.admit_context_compaction(
                        current.principal(),
                        &selection,
                        &model_inference_manifest,
                        dispatch_request.request(),
                    )
                })
                .await?;
                Ok::<_, AiError>(crate::runtime::CompactionDispatchAdmission {
                    provider,
                    reader: reader.clone(),
                    clock: self.clock.clone(),
                    lease: lease.clone(),
                    selection,
                })
            }
            .await;
            let Ok(admission) = admission else {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportProviderFailed);
            };
            context.set_compaction_admission(admission);
        }
        // Read from the same registered provider that sends the request: the
        // OpenAI adapter sends `store` equal to this declaration.
        let provider_retains_responses = self
            .runtime
            .provider_capabilities(&plan.provider_kind)
            .is_some_and(|capabilities| capabilities.provider_retained_continuation);
        let dispatch = if let Some(responder) = &dynamic_responder {
            let responder: Arc<dyn ProviderDynamicToolResponder> = responder.clone();
            heap_future(|| {
                self.runtime.dispatch_provider_request_with_dynamic_tools(
                    &plan.provider_kind,
                    dispatch_request,
                    context,
                    responder,
                )
            })
            .await
        } else {
            heap_future(|| {
                self.runtime.dispatch_provider_request(
                    &plan.provider_kind,
                    dispatch_request,
                    context,
                )
            })
            .await
        };
        let mut stream = match dispatch {
            crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error) => {
                self.record_provider_error(&error);
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(if matches!(error, ProviderError::ToolSourceUnavailable) {
                    AiError::PreTransportToolSourceUnavailable
                } else {
                    AiError::PreTransportProviderFailed
                });
            }
            crate::AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => {
                let error = self.classify_dispatched_provider_error(&error);
                crate::orm_support::heap_future(|| {
                    self.budget_service.reconcile(
                        &current,
                        AiBudgetReconciliation {
                            reservation_id: reservation.id(),
                            attempt_id: lease.attempt_id(),
                            lease_generation: lease.lease_generation(),
                            actual: None,
                            cached_input_tokens: None,
                            outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                        },
                    )
                })
                .await?;
                return Err(error);
            }
            crate::AiProviderDispatchOutcome::Dispatched(stream) => stream,
        };
        crate::orm_support::heap_future(|| {
            self.budget_service.reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                },
            )
        })
        .await?;
        let mut events = Vec::new();
        let mut last_retained_event_bytes = 0;
        let mut total_bytes = 0usize;
        let mut usage = None;
        let mut provider_response_id = None;
        let mut completed = false;
        let mut started_tool_calls = BTreeMap::new();
        let mut completed_tool_calls = BTreeMap::new();
        let mut tool_call_order = Vec::new();
        let mut tool_argument_bytes = BTreeMap::<String, usize>::new();
        let mut started_builtin_calls = BTreeMap::<String, String>::new();
        let mut completed_builtin_calls = BTreeSet::new();
        let mut reasoning_summary_bytes = 0_u64;
        let mut stateless_native_item_rejected = false;
        let mut live_coalescer = self
            .live_delta_sink
            .as_ref()
            .map(|_| AiLiveDeltaCoalescer::new(self.live_delta_limits));
        let mut activity_coalescer = self
            .provider_activity_sink
            .as_ref()
            .map(|_| AiProviderActivityCoalescer::new(self.live_delta_limits));
        loop {
            let item = if live_coalescer.is_some() || activity_coalescer.is_some() {
                match heap_future(|| {
                    next_live_provider_event(
                        &mut stream,
                        &lease_state,
                        self.live_delta_limits.maximum_delay(),
                    )
                })
                .await
                {
                    LiveProviderPoll::Event(item) => item,
                    LiveProviderPoll::Flush(active_lease) => {
                        if let Some(coalescer) = live_coalescer.as_mut() {
                            let batches = coalescer.flush_due(Instant::now())?;
                            heap_future(|| {
                                self.persist_live_batches(
                                    &active_lease,
                                    &live_scope,
                                    &live_correlation_id,
                                    &live_provider_kind,
                                    &provider_model,
                                    provider_response_id.as_deref(),
                                    reservation.id(),
                                    &batches,
                                )
                            })
                            .await?;
                        }
                        if let Some(coalescer) = activity_coalescer.as_mut() {
                            let activities = coalescer.flush_due(Instant::now())?;
                            heap_future(|| {
                                self.persist_provider_activities(
                                    &active_lease,
                                    &live_scope,
                                    &live_correlation_id,
                                    &live_provider_kind,
                                    &provider_model,
                                    provider_response_id.as_deref(),
                                    reservation.id(),
                                    &activities,
                                )
                            })
                            .await?;
                        }
                        continue;
                    }
                }
            } else {
                stream.next().await
            };
            let Some(item) = item else {
                break;
            };
            if stateless_native_item_rejected {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolViolation);
                return Err(AiError::ProviderFailed);
            }
            let event = match item {
                Ok(event) => event,
                Err(error @ ProviderError::StatelessNativeItemRejected) => {
                    self.record_provider_error(&error);
                    stateless_native_item_rejected = true;
                    continue;
                }
                Err(error) => {
                    return Err(self.classify_dispatched_provider_error(&error));
                }
            };
            let event_bytes = serde_json::to_vec(&event)
                .map_err(|_| AiError::ProviderFailed)?
                .len();
            total_bytes = total_bytes
                .checked_add(event_bytes)
                .ok_or(AiError::ProviderFailed)?;
            if event_bytes > self.limits.maximum_event_bytes
                || total_bytes > self.limits.maximum_total_event_bytes
            {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolFrameLimit);
                return Err(AiError::ProviderFailed);
            }
            retain_provider_event(
                &mut events,
                &mut last_retained_event_bytes,
                &event,
                event_bytes,
                self.limits,
            )
            .inspect_err(|_| {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolFrameLimit);
            })?;
            match &event {
                ProviderEvent::ResponseStarted { response_id }
                | ProviderEvent::ResponseCompleted { response_id } => {
                    if response_id
                        .as_ref()
                        .is_some_and(|value| value.len() > 1_024)
                    {
                        return Err(AiError::ProviderFailed);
                    }
                    if response_id.is_some() {
                        provider_response_id.clone_from(response_id);
                    }
                    if matches!(event, ProviderEvent::ResponseCompleted { .. }) {
                        completed = true;
                    }
                }
                ProviderEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                } => usage = Some((*input_tokens, *output_tokens, *cached_input_tokens)),
                ProviderEvent::ReasoningSummaryDelta { text } => {
                    let maximum = request_snapshot
                        .reasoning_summary
                        .maximum_bytes()
                        .ok_or(AiError::ProviderFailed)?;
                    reasoning_summary_bytes = reasoning_summary_bytes
                        .checked_add(
                            u64::try_from(text.len()).map_err(|_| AiError::ProviderFailed)?,
                        )
                        .filter(|bytes| *bytes <= maximum)
                        .ok_or(AiError::ProviderFailed)?;
                }
                ProviderEvent::Citation { citation } => {
                    citation.validate().map_err(|_| AiError::ProviderFailed)?;
                }
                ProviderEvent::ToolCallStarted { call_id, tool_id } => {
                    if !valid_provider_call_id(call_id)
                        || !offered_tools.contains_key(tool_id)
                        || started_tool_calls.contains_key(call_id)
                        || started_builtin_calls.contains_key(call_id)
                        || tool_call_order.len() >= self.limits.maximum_tool_calls
                    {
                        return Err(AiError::ProviderFailed);
                    }
                    started_tool_calls.insert(call_id.clone(), tool_id.clone());
                    tool_argument_bytes.insert(call_id.clone(), 0);
                    tool_call_order.push(call_id.clone());
                }
                ProviderEvent::ToolArgumentsDelta { call_id, delta } => {
                    let Some(total) = tool_argument_bytes.get_mut(call_id) else {
                        return Err(AiError::ProviderFailed);
                    };
                    *total = total
                        .checked_add(delta.len())
                        .ok_or(AiError::ProviderFailed)?;
                    if *total > self.limits.maximum_event_bytes {
                        return Err(AiError::ProviderFailed);
                    }
                }
                ProviderEvent::ToolCallCompleted { call_id, arguments } => {
                    let Some(tool_id) = started_tool_calls.get(call_id) else {
                        return Err(AiError::ProviderFailed);
                    };
                    if completed_tool_calls.contains_key(call_id) {
                        return Err(AiError::ProviderFailed);
                    }
                    let Some(offer) = offered_tools.get(tool_id) else {
                        return Err(AiError::ProviderFailed);
                    };
                    let validator = offer.validator().map_err(|_| AiError::ProviderFailed)?;
                    let definition = offer.definition();
                    if !validator.is_valid(arguments) {
                        let rejected = if let Some(responder) = &dynamic_responder {
                            responder
                                .has_persisted_schema_rejection(call_id, tool_id, arguments)
                                .await
                        } else {
                            false
                        };
                        if !rejected {
                            return Err(AiError::ProviderFailed);
                        }
                    }
                    completed_tool_calls.insert(
                        call_id.clone(),
                        AiProviderToolCall {
                            call_id: call_id.clone(),
                            tool_id: crate::AiToolId::parse(tool_id.clone())
                                .map_err(|_| AiError::ProviderFailed)?,
                            provider_name: definition.provider_name.clone(),
                            tool_fingerprint: definition.fingerprint.clone(),
                            arguments: arguments.clone(),
                        },
                    );
                }
                ProviderEvent::BuiltinToolStarted { call_id, kind } => {
                    if !valid_provider_call_id(call_id)
                        || !offered_builtin_kinds.contains(kind.as_str())
                        || started_tool_calls.contains_key(call_id)
                        || started_builtin_calls.contains_key(call_id)
                        || started_builtin_calls.len() >= maximum_normalized_builtin_tool_calls
                    {
                        return Err(AiError::ProviderFailed);
                    }
                    started_builtin_calls.insert(call_id.clone(), kind.clone());
                }
                ProviderEvent::BuiltinToolCompleted { call_id, .. }
                    if !started_builtin_calls.contains_key(call_id)
                        || !completed_builtin_calls.insert(call_id.clone()) =>
                {
                    return Err(AiError::ProviderFailed);
                }
                _ => {}
            }
            if let Some(coalescer) = live_coalescer.as_mut() {
                let batches = coalescer.push_event(&event, Instant::now())?;
                let active_lease = lease_state.lock().await.clone();
                heap_future(|| {
                    self.persist_live_batches(
                        &active_lease,
                        &live_scope,
                        &live_correlation_id,
                        &live_provider_kind,
                        &provider_model,
                        provider_response_id.as_deref(),
                        reservation.id(),
                        &batches,
                    )
                })
                .await?;
            }
            if let Some(coalescer) = activity_coalescer.as_mut() {
                let activities = coalescer.push_event(&event, Instant::now())?;
                let active_lease = lease_state.lock().await.clone();
                heap_future(|| {
                    self.persist_provider_activities(
                        &active_lease,
                        &live_scope,
                        &live_correlation_id,
                        &live_provider_kind,
                        &provider_model,
                        provider_response_id.as_deref(),
                        reservation.id(),
                        &activities,
                    )
                })
                .await?;
            }
        }
        if let Some(coalescer) = live_coalescer.as_mut() {
            let batches = coalescer.flush_all()?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                self.persist_live_batches(
                    &active_lease,
                    &live_scope,
                    &live_correlation_id,
                    &live_provider_kind,
                    &provider_model,
                    provider_response_id.as_deref(),
                    reservation.id(),
                    &batches,
                )
            })
            .await?;
        }
        if let Some(coalescer) = activity_coalescer.as_mut() {
            let activities = coalescer.flush_all()?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                self.persist_provider_activities(
                    &active_lease,
                    &live_scope,
                    &live_correlation_id,
                    &live_provider_kind,
                    &provider_model,
                    provider_response_id.as_deref(),
                    reservation.id(),
                    &activities,
                )
            })
            .await?;
        }
        let Some((input_tokens, output_tokens, cached_input_tokens)) = usage else {
            return Err(AiError::ProviderFailed);
        };
        if !completed {
            return Err(AiError::ProviderFailed);
        }
        if started_tool_calls.len() != completed_tool_calls.len() {
            return Err(AiError::ProviderFailed);
        }
        if started_builtin_calls.len() != completed_builtin_calls.len() {
            return Err(AiError::ProviderFailed);
        }
        if stateless_native_item_rejected
            && (request_snapshot.continuation_mode != ModelContinuationMode::StatelessReplay
                || provider_response_id.is_some()
                || events.iter().any(|event| {
                    !matches!(
                        event,
                        ProviderEvent::ResponseStarted { response_id: None }
                            | ProviderEvent::ReasoningSummaryDelta { .. }
                            | ProviderEvent::Usage { .. }
                            | ProviderEvent::ResponseCompleted { response_id: None }
                    )
                }))
        {
            self.record_provider_failure(AiProviderFailureCategory::ProtocolViolation);
            return Err(AiError::ProviderFailed);
        }
        let mut builtin_usage = AiProviderBuiltinUsage::default();
        for (call_id, kind) in &started_builtin_calls {
            if !completed_builtin_calls.contains(call_id) {
                return Err(AiError::ProviderFailed);
            }
            builtin_usage.record(kind)?;
        }
        let mut tool_calls = Vec::with_capacity(tool_call_order.len());
        for call_id in tool_call_order {
            tool_calls.push(
                completed_tool_calls
                    .remove(&call_id)
                    .ok_or(AiError::ProviderFailed)?,
            );
        }
        let (interactive_tool_results, native_control_receipts) = if let Some(responder) =
            &dynamic_responder
        {
            let outcomes = responder.results().await;
            if outcomes.len() != tool_calls.len() {
                return Err(AiError::ProviderFailed);
            }
            let mut applications = Vec::new();
            let mut controls = Vec::new();
            let mut outcomes_by_call = BTreeMap::new();
            for outcome in outcomes {
                let Some(ModelInputBlock::ToolResult { call_id, .. }) = outcome.model_input()
                else {
                    return Err(AiError::ProviderFailed);
                };
                if outcomes_by_call.insert(call_id.clone(), outcome).is_some() {
                    return Err(AiError::ProviderFailed);
                }
            }
            for call in &tool_calls {
                let outcome = outcomes_by_call
                    .remove(call.call_id())
                    .ok_or(AiError::ProviderFailed)?;
                if !matches!(outcome.model_input(), Some(ModelInputBlock::ToolResult {call_id, tool_id, ..}) if call_id == call.call_id() && tool_id == call.tool_id().as_str())
                {
                    return Err(AiError::ProviderFailed);
                }
                match outcome {
                    AiProviderDynamicToolOutcome::Application(result) => applications.push(*result),
                    AiProviderDynamicToolOutcome::NativeControl(receipt) => controls.push(*receipt),
                }
            }
            (applications, controls)
        } else {
            (Vec::new(), Vec::new())
        };
        if (request_snapshot.continuation_mode == ModelContinuationMode::StatelessReplay
            && provider_response_id.is_some())
            || (request_snapshot.continuation_mode == ModelContinuationMode::ProviderRetained
                && !tool_calls.is_empty()
                && provider_response_id.is_none())
        {
            return Err(AiError::ProviderFailed);
        }

        let observation = AiProviderUsageObservation {
            scope: plan.budget.scope.clone(),
            provider_kind: plan.provider_kind.clone(),
            model: provider_model.clone(),
            pricing_policy_version: plan.budget.pricing_policy_version,
            input_tokens,
            output_tokens,
            cached_input_tokens,
            builtin_usage,
            tool_result_image_units: match &dynamic_responder {
                Some(responder) => *responder.disclosed_image_units.lock().await,
                None => historical_image_units,
            },
        };
        let actual =
            crate::orm_support::heap_future(|| self.usage_accounting.settle(&observation)).await?;
        if actual.input_tokens != input_tokens
            || actual.output_tokens != output_tokens
            || actual.runs != 1
            || actual.image_units < observation.tool_result_image_units()
        {
            return Err(AiError::ProviderFailed);
        }
        let current = heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await?;
        crate::orm_support::heap_future(|| {
            self.budget_service.reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    actual: Some(actual),
                    cached_input_tokens: Some(cached_input_tokens),
                    outcome: AiBudgetReconciliationOutcome::Commit,
                },
            )
        })
        .await?;

        if stateless_native_item_rejected {
            return Err(AiError::StatelessNativeItemRejected);
        }

        Ok(AiProviderCallResult {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: plan.provider_kind,
            provider_model,
            events,
            usage: actual,
            cached_input_tokens,
            builtin_usage,
            provider_response_id,
            budget_reservation_id: reservation.id(),
            previous_response_id,
            previous_continuation_reference,
            tool_calls,
            request_snapshot,
            model_inference_manifest,
            replay_tool_transfers,
            interactive_tool_results,
            native_control_receipts,
            provider_session_claim: None,
            static_offering_reset_receipt: plan.static_offering_reset_receipt,
            provider_retains_responses,
        })
    }

    async fn resolve_provider_attachments(
        &self,
        resolver: &dyn AiProviderAttachmentResolver,
        principal: &ResolvedPrincipal,
        lease: &AiRunLease,
        scope: &AiScope,
        request: &ModelRequest,
    ) -> Result<Vec<AiResolvedProviderAttachment>, AiError> {
        let attachment_requests = request
            .input
            .iter()
            .filter(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            .map(AiProviderAttachmentRequest::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        if attachment_requests.len() > self.attachment_limits.maximum_attachments {
            return Err(AiError::InvalidInput(
                "provider attachment count exceeds deployment limit".to_owned(),
            ));
        }
        let mut total_bytes = 0_u64;
        let mut resolved = Vec::with_capacity(attachment_requests.len());
        for attachment in attachment_requests {
            if attachment.byte_count() > self.attachment_limits.maximum_attachment_bytes {
                return Err(AiError::InvalidInput(
                    "provider attachment exceeds deployment byte limit".to_owned(),
                ));
            }
            total_bytes = total_bytes
                .checked_add(attachment.byte_count())
                .ok_or_else(|| {
                    AiError::InvalidInput("provider attachment total overflow".to_owned())
                })?;
            if total_bytes > self.attachment_limits.maximum_total_bytes {
                return Err(AiError::InvalidInput(
                    "provider attachments exceed deployment total byte limit".to_owned(),
                ));
            }
            let item = resolver
                .resolve_for_provider(principal, lease.session_id(), scope, &attachment)
                .await?;
            if item.request() != &attachment {
                return Err(AiError::ReauthorizationFailed);
            }
            resolved.push(item);
        }
        Ok(resolved)
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_live_batches(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        correlation_id: &str,
        provider_kind: &ProviderKind,
        provider_model: &str,
        provider_response_id: Option<&str>,
        budget_reservation_id: AiBudgetReservationId,
        batches: &[AiLiveDeltaBatch],
    ) -> Result<(), AiError> {
        let Some(sink) = &self.live_delta_sink else {
            return Ok(());
        };
        for batch in batches {
            let context = AiLiveDeltaPersistenceContext::new(
                lease,
                scope.clone(),
                correlation_id.to_owned(),
                provider_kind.clone(),
                provider_model.to_owned(),
                provider_response_id.map(str::to_owned),
                budget_reservation_id,
            );
            sink.persist_batch(lease, &context, batch).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_provider_activities(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        correlation_id: &str,
        provider_kind: &ProviderKind,
        provider_model: &str,
        provider_response_id: Option<&str>,
        budget_reservation_id: AiBudgetReservationId,
        activities: &[AiProviderActivity],
    ) -> Result<(), AiError> {
        let Some(sink) = &self.provider_activity_sink else {
            return Ok(());
        };
        for activity in activities {
            let context = AiLiveDeltaPersistenceContext::new(
                lease,
                scope.clone(),
                correlation_id.to_owned(),
                provider_kind.clone(),
                provider_model.to_owned(),
                provider_response_id.map(str::to_owned),
                budget_reservation_id,
            );
            sink.persist_activity(lease, &context, activity).await?;
        }
        Ok(())
    }

    async fn authorize_and_audit_transfers(
        &self,
        lease: &AiRunLease,
        plan: &AiProviderCallPlan,
        budget: crate::AuthorizedBudgetReservation,
        native_session_claim: Option<&Arc<Mutex<crate::AiProviderSessionClaim>>>,
    ) -> Result<(ProviderRequestContext, u64, Vec<AiEgressManifest>), AiError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            heap_future(|| {
                self.authorize_and_audit_transfers_inner(lease, plan, budget, native_session_claim)
            }),
        )
        .await
        .map_err(|_| {
            if native_session_claim.is_some() {
                AiError::PreTransportToolSourceUnavailable
            } else {
                AiError::ToolExecutionFailed
            }
        })?
    }

    async fn authorize_and_audit_transfers_inner(
        &self,
        lease: &AiRunLease,
        plan: &AiProviderCallPlan,
        budget: crate::AuthorizedBudgetReservation,
        native_session_claim: Option<&Arc<Mutex<crate::AiProviderSessionClaim>>>,
    ) -> Result<(ProviderRequestContext, u64, Vec<AiEgressManifest>), AiError> {
        let source_failure = |error| {
            if native_session_claim.is_some() {
                AiError::PreTransportToolSourceUnavailable
            } else {
                error
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut image_bytes = 0_u64;
        let mut image_count = 0_u64;
        let mut image_pixels = 0_u64;
        let mut image_sources = BTreeSet::new();
        let mut retained_images = Vec::new();
        let mut authorized = Vec::with_capacity(plan.transfers.len());
        for manifest in &plan.transfers {
            let mut sources = Vec::new();
            for source in &manifest.sources {
                if source.kind == "application_tool_result" && source.reference.starts_with("v2:") {
                    let service = self
                        .tool_result_source_service
                        .as_ref()
                        .ok_or(AiError::EgressDenied)?;
                    let id = crate::tool_media::source_call_hint(&source.reference)
                        .ok_or(AiError::EgressDenied)?;
                    let context = service
                        .reopen_tool_result_source(
                            lease,
                            crate::AiToolCallId(id),
                            crate::AiToolResultDisclosurePurpose::History,
                        )
                        .await
                        .map_err(source_failure)?;
                    if context.data_source() != *source {
                        return Err(AiError::EgressDenied);
                    }
                    let origin = context.execution_provenance();
                    let exact_output = plan.request.input.iter().any(|input| {
                        matches!(input, ModelInputBlock::ToolResult {call_id,tool_id,output}
                            if call_id == origin.provider_call_id()
                                && service.runtime().tool_catalog().descriptors().any(|descriptor|
                                    descriptor.id.as_str() == tool_id && descriptor.fingerprint == origin.tool_fingerprint())
                                && crate::orm_tools::canonical_json_hash(output).ok().as_deref() == Some(context.result_sha256()))
                    });
                    let exact_native_outcome = plan.native_reset_evidence.as_ref().is_some_and(|evidence| {
                        evidence.tool_call_id == id
                            && evidence.session_id == lease.session_id()
                            && evidence.run_id == lease.run_id()
                            && evidence.attempt_id == lease.attempt_id()
                            && evidence.lease_generation == lease.lease_generation()
                            && plan.request.input.iter().any(|input| {
                                matches!(input, ModelInputBlock::Json { value }
                                    if crate::provider::native_approved_outcome_hash(value).as_deref() == Some(evidence.outcome_hash.as_str())
                                        && crate::orm_tools::canonical_json_hash(&value["output"]).ok().as_deref() == Some(context.result_sha256()))
                            })
                    });
                    let exact_retained_cursor = if let Some(claim) = native_session_claim {
                        let claim = claim.lock().await;
                        if origin.provider_session_binding_id() == Some(claim.binding_id()) {
                            let binding = crate::orm_provider_session::AiProviderSessionBindingRecord::find_by_id(
                                service.run_service().custody_database(), &claim.binding_id()).await.map_err(|_| AiError::PersistenceFailed)?
                                .ok_or(AiError::Conflict)?;
                            context.original_provider_cursor_fingerprint()
                                == Some(binding.cursor_fingerprint.as_str())
                                && binding.claimed_run_id == Some(lease.run_id().0)
                                && binding.claimed_attempt_id == Some(lease.attempt_id())
                                && binding.claimed_run_lease_generation
                                    == Some(lease.lease_generation())
                                && binding.claim_generation == claim.binding_claim_generation()
                                && binding.state == "claimed"
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !exact_output && !exact_native_outcome && !exact_retained_cursor {
                        return Err(AiError::EgressDenied);
                    }
                    if manifest.capability == AiEgressCapability::ModelInference
                        && !context.images().is_empty()
                        && image_sources.insert(context.source_reference())
                    {
                        let images = tokio::time::timeout_at(
                            tokio::time::Instant::from_std(deadline),
                            service.authorize_retained_image_analysis(lease, &context, manifest),
                        )
                        .await
                        .map_err(|_| source_failure(AiError::ToolExecutionFailed))?
                        .map_err(source_failure)?;
                        image_count = image_count
                            .checked_add(images.len() as u64)
                            .ok_or(AiError::EgressDenied)?;
                        image_bytes = images
                            .iter()
                            .try_fold(image_bytes, |sum, image| {
                                sum.checked_add(image.byte_count())
                            })
                            .ok_or(AiError::EgressDenied)?;
                        image_pixels = images
                            .iter()
                            .try_fold(image_pixels, |sum, image| {
                                let reference = image.reference();
                                sum.checked_add(
                                    u64::from(reference.width()) * u64::from(reference.height()),
                                )
                            })
                            .ok_or(AiError::EgressDenied)?;
                        if image_count > 4
                            || image_count > plan.budget.estimate.image_units
                            || image_bytes > 16 * 1024 * 1024
                            || image_pixels > 16_000_000
                            || std::time::Instant::now() >= deadline
                        {
                            return Err(source_failure(AiError::EgressDenied));
                        }
                        retained_images.extend(images);
                    }
                    if !sources
                        .iter()
                        .any(|prior: &crate::AiToolResultDisclosureContext| {
                            prior.source_reference() == context.source_reference()
                        })
                    {
                        sources.push(context);
                    }
                }
            }
            // One effective inference proof covers the complete actual transport, including
            // reopened protected pixels. Separate source policies cannot split count/byte limits.
            let mut effective = manifest.clone();
            if manifest.capability == AiEgressCapability::ModelInference
                && !retained_images.is_empty()
            {
                validate_combined_media_batch(
                    &plan.request,
                    &retained_images,
                    self.attachment_limits,
                    plan.budget.estimate.image_units,
                )
                .map_err(source_failure)?;
                for source in &sources {
                    for image in &retained_images {
                        if source.images().contains(image.reference()) {
                            let reference =
                                image.reference().egress_source(source, image.byte_count());
                            if !effective.sources.contains(&reference) {
                                effective.sources.push(reference);
                            }
                        }
                    }
                }
                effective.attachment_count = u32::try_from(
                    plan.request
                        .input
                        .iter()
                        .filter(|input| matches!(input, ModelInputBlock::Attachment { .. }))
                        .count(),
                )
                .map_err(|_| AiError::EgressDenied)?
                .checked_add(
                    u32::try_from(retained_images.len()).map_err(|_| AiError::EgressDenied)?,
                )
                .ok_or(AiError::EgressDenied)?;
                effective.estimated_bytes = plan
                    .request
                    .conservative_provider_egress_bytes(&plan.provider_kind)
                    .map_err(|_| AiError::EgressDenied)?
                    .checked_add(
                        retained_image_egress_bytes(&retained_images)
                            .ok_or(AiError::EgressDenied)?,
                    )
                    .ok_or(AiError::EgressDenied)?;
            }
            let manifest = &effective;
            let decision = if sources.is_empty() {
                self.runtime
                    .authorize_egress(lease.principal_reference(), manifest)
                    .await?
            } else {
                self.runtime
                    .authorize_tool_source_egress(lease.principal_reference(), manifest, &sources)
                    .await
                    .map_err(source_failure)?
            };
            self.egress_audit.record(manifest, &decision).await?;
            let proof = match decision.authorize(manifest) {
                Ok(proof) => proof,
                Err(error)
                    if !sources.is_empty()
                        && native_session_claim.is_some()
                        && manifest.capability == AiEgressCapability::ModelInference =>
                {
                    // A normal current source-hook DENY is eligible for withholding only if the
                    // independently checked ordinary component still admits. General denials
                    // remain closed rather than being reclassified as unavailable history.
                    let ordinary =
                        crate::tool_media::ordinary_source_component(manifest, &sources)?;
                    let ordinary_decision = self
                        .runtime
                        .authorize_egress(lease.principal_reference(), &ordinary)
                        .await?;
                    self.egress_audit
                        .record(&ordinary, &ordinary_decision)
                        .await?;
                    ordinary_decision.authorize(&ordinary)?;
                    return Err(source_failure(error));
                }
                Err(error) => return Err(error),
            };
            authorized.push((manifest.clone(), proof));
        }
        let effective_transfers = authorized
            .iter()
            .map(|(manifest, _)| manifest.clone())
            .collect();
        let mut authorized = authorized.into_iter();
        let (inference_manifest, inference_proof) =
            authorized.next().ok_or(AiError::EgressDenied)?;
        let mut context = ProviderRequestContext::new(
            lease.session_id(),
            lease.run_id(),
            &plan.correlation_id,
            budget,
            inference_manifest,
            inference_proof,
        )?;
        for (manifest, proof) in authorized {
            context = context.with_authorized_transfer(manifest, proof)?;
        }
        if std::time::Instant::now() >= deadline {
            return Err(source_failure(AiError::ToolExecutionFailed));
        }
        Ok((
            context
                .with_run_binding(crate::AiProviderRunBinding::from_lease(lease)?)?
                .with_retained_tool_result_images(retained_images)
                .map_err(source_failure)?,
            image_bytes,
            effective_transfers,
        ))
    }

    async fn release_unstarted(
        &self,
        lease: &AiRunLease,
        reservation: &AiBudgetReservation,
    ) -> Result<(), AiError> {
        let current = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        self.budget_service
            .reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::ReleaseUnused,
                },
            )
            .await?;
        Ok(())
    }
}

/// Classifies only closed local refusals from an execution path that has not
/// called transport. Call only before reservation, or after durable release.
/// Reservation/release failures and all post-dispatch errors bypass this helper.
fn classify_unstarted_provider_error(error: AiError) -> AiError {
    match error {
        AiError::BudgetDenied => AiError::PreTransportBudgetDenied,
        AiError::InvalidConfiguration(_)
        | AiError::InvalidInput(_)
        | AiError::NotFound
        | AiError::Conflict
        | AiError::Forbidden
        | AiError::EgressDenied
        | AiError::ReauthorizationFailed
        | AiError::RuntimeNotReady
        | AiError::PersistenceFailed => AiError::PreTransportProviderFailed,
        // An unknown callback error is not proof of a clean refusal. In
        // particular, a generic provider/tool failure may describe an effect.
        error => error,
    }
}

fn valid_provider_call_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
