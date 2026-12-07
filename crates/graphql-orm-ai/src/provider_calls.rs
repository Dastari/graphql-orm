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
mod tests {
    mod brokered_mutation_tests;
    mod entity_reference_tests;
    mod native_coordinator_tests;
    #[cfg(not(feature = "tool-media-image"))]
    mod tool_media_disabled_tests;
    #[cfg(feature = "tool-media-image")]
    mod tool_media_tests;

    use std::sync::{
        RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use super::*;
    use agql_auth::{
        AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
        ResolvedPrincipal, SessionContext, SystemClock,
    };
    use async_trait::async_trait;
    use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
    use graphql_orm::graphql::filters::UuidFilter;
    #[cfg(feature = "provider-openai-core")]
    use graphql_orm::graphql::orm::Entity;
    use graphql_orm::graphql::orm::{
        AiMutationExecutionPolicy, ApplyOptions, ConditionalUpdateOutcome,
        GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
        GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
        GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
        GraphqlSemanticTypeKind, GraphqlSemanticTypeRef, GraphqlSubscriptionConditionField,
        GraphqlSubscriptionConditionOperator, GraphqlSubscriptionObservationDescriptor,
        GraphqlSubscriptionReplayMode, OrmSchemaModule, TransactionMode,
    };
    use graphql_orm::graphql::pagination::KeysetConnectionInput;
    use graphql_orm::prelude::{Database, SqliteBackend};
    #[cfg(feature = "provider-openai-core")]
    use graphql_orm::prelude::{GraphQLEntity, GraphQLOperations};
    use serde_json::json;
    use sha2::Digest;
    use time::{Duration, OffsetDateTime};
    use uuid::Uuid;

    use crate::orm_runs::{
        PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool,
        coordinator_checkpoint_hash,
    };
    use crate::orm_tools::AutomaticMutationTestFault;
    use crate::persistence::*;
    #[cfg(feature = "provider-openai-core")]
    use crate::providers::MockBackgroundRetrievalFailure;
    use crate::*;

    #[cfg(feature = "provider-openai-core")]
    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        serde::Serialize,
        serde::Deserialize,
        Clone,
        Debug,
        PartialEq,
    )]
    #[graphql_entity(
        table = "graphql_orm_ai_provider_background_submissions",
        plural = "LegacyGraphqlOrmAiProviderBackgroundSubmissions",
        default_sort = "created_at ASC"
    )]
    struct LegacyProviderBackgroundSubmissionRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "uuid")]
        id: graphql_orm::uuid::Uuid,
        #[unique]
        submission_key: String,
        #[filterable(type = "uuid")]
        session_id: graphql_orm::uuid::Uuid,
        #[filterable(type = "uuid")]
        run_id: graphql_orm::uuid::Uuid,
        #[unique]
        #[filterable(type = "uuid")]
        attempt_id: graphql_orm::uuid::Uuid,
        lease_generation: i64,
        provider_kind: String,
        provider_profile_id: String,
        provider_model: String,
        maximum_output_tokens: i64,
        provider_store: Option<bool>,
        request_hash: String,
        #[unique]
        budget_reservation_id: graphql_orm::uuid::Uuid,
        egress_decision_id: graphql_orm::uuid::Uuid,
        egress_manifest_hash: String,
        #[unique]
        provider_response_id: Option<String>,
        provider_status: Option<String>,
        #[filterable(type = "string")]
        state: String,
        safe_error_code: Option<String>,
        #[sortable]
        created_at: i64,
        provider_created_at: Option<i64>,
        submitted_at: Option<i64>,
        #[graphql_orm(version, default = "0")]
        row_version: i64,
    }

    struct Resolver(AuthPrincipal);

    struct BrokerCurrentIndex(Arc<AiCapabilityIndex>);

    impl AiCurrentCapabilityIndex for BrokerCurrentIndex {
        fn current_index(
            &self,
            _run: &AiCapabilityRunBinding,
        ) -> Result<Arc<AiCapabilityIndex>, AiError> {
            Ok(Arc::clone(&self.0))
        }
    }

    struct BrokerAuthority {
        allowed: AtomicBool,
        policy_fingerprint: RwLock<String>,
    }

    #[async_trait]
    impl AiCapabilityAuthorityPolicy for BrokerAuthority {
        async fn authorize(
            &self,
            _principal: &ResolvedPrincipal,
            _owning_index: &AiCapabilityIndex,
            _entry: &AiCapabilityIndexEntry,
            _run: &AiCapabilityRunBinding,
        ) -> Result<AiCapabilityAuthorityDecision, AiError> {
            Ok(AiCapabilityAuthorityDecision {
                allowed: self.allowed.load(Ordering::SeqCst),
                policy_fingerprint: self
                    .policy_fingerprint
                    .read()
                    .map_err(|_| AiError::PersistenceFailed)?
                    .clone(),
            })
        }
    }

    struct CountingResolver {
        principal: AuthPrincipal,
        resolutions: Arc<AtomicUsize>,
    }

    fn resolve_test_principal(
        principal: &AuthPrincipal,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        let mut authoritative = principal.clone();
        if let AuthPrincipal::User(user) = &mut authoritative
            && user.token_claims.audience.is_none()
        {
            user.token_claims.audience = reference.audience.clone();
        }
        ResolvedPrincipal::new(reference.clone(), authoritative, OffsetDateTime::now_utc())
    }

    #[async_trait]
    impl CurrentPrincipalResolver for CountingResolver {
        async fn resolve(
            &self,
            reference: &agql_auth::PrincipalReference,
        ) -> agql_auth::AuthResult<ResolvedPrincipal> {
            self.resolutions.fetch_add(1, Ordering::SeqCst);
            resolve_test_principal(&self.principal, reference)
        }
    }

    #[async_trait]
    impl CurrentPrincipalResolver for Resolver {
        async fn resolve(
            &self,
            reference: &agql_auth::PrincipalReference,
        ) -> agql_auth::AuthResult<ResolvedPrincipal> {
            resolve_test_principal(&self.0, reference)
        }
    }

    struct AllowAccess;

    #[async_trait]
    impl AiAccessPolicy for AllowAccess {
        async fn can_access_scope(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("provider_test", "access-v1")
        }

        async fn can_access_session(
            &self,
            _principal: &AuthPrincipal,
            _session_id: AiSessionId,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("provider_test", "access-v1")
        }
    }

    #[cfg(feature = "provider-openai-core")]
    struct RevocableAccess(Arc<AtomicBool>);

    #[cfg(feature = "provider-openai-core")]
    #[async_trait]
    impl AiAccessPolicy for RevocableAccess {
        async fn can_access_scope(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            if self.0.load(Ordering::SeqCst) {
                AiAccessDecision::allow("provider_test", "access-v1")
            } else {
                AiAccessDecision::deny("provider_test_revoked", "access-v2")
            }
        }

        async fn can_access_session(
            &self,
            _principal: &AuthPrincipal,
            _session_id: AiSessionId,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            if self.0.load(Ordering::SeqCst) {
                AiAccessDecision::allow("provider_test", "access-v1")
            } else {
                AiAccessDecision::deny("provider_test_revoked", "access-v2")
            }
        }
    }

    struct AllowEgress;

    #[async_trait]
    impl AiEgressPolicy for AllowEgress {
        async fn authorize(
            &self,
            principal: &ResolvedPrincipal,
            manifest: &AiEgressManifest,
        ) -> AiEgressDecision {
            AiEgressDecision::allow(manifest, "egress-v1", principal.principal().subject())
        }
    }

    struct ContextFactory;

    #[async_trait]
    impl GraphqlRequestContextFactory for ContextFactory {
        async fn build(
            &self,
            principal: &ResolvedPrincipal,
            _target: &GraphqlExecutionTarget,
            _request: &ToolGraphqlRequest,
        ) -> Result<GraphqlRequestContext, ToolExecutionError> {
            Ok(GraphqlRequestContext::new(
                principal.principal().subject().to_owned(),
            ))
        }
    }

    #[path = "broker_count_description_tests.rs"]
    mod broker_count_description_tests;

    #[path = "pre_execution_rejection_tests.rs"]
    mod pre_execution_rejection_tests;

    struct Executor {
        refusal: Arc<AtomicUsize>,
        fail: Arc<AtomicBool>,
        completed: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AuthenticatedGraphqlExecutor for Executor {
        async fn execute_registered(
            &self,
            context: GraphqlRequestContext,
            binding: &crate::AiRegisteredToolExecutionBinding,
            request: ToolGraphqlRequest,
        ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
            use crate::ToolPreExecutionRejectionReason as Reason;
            match if binding.operation_kind() == crate::AiToolOperationKind::Mutation {
                self.refusal.load(Ordering::SeqCst)
            } else {
                0
            } {
                1 => {
                    return Err(ToolExecutionError::RejectedBeforeExecution(
                        binding
                            .reject_before_execution(&request, Reason::AuthenticationRequired)?,
                    ));
                }
                2 => {
                    return Err(ToolExecutionError::RejectedBeforeExecution(
                        crate::ToolPreExecutionRejection::attest_trusted(
                            "a".repeat(64),
                            Reason::ConsentRequired,
                        )?,
                    ));
                }
                3 => {
                    return Ok(ToolGraphqlResponse {
                        data: json!(null),
                        error_codes: vec!["NOT_STARTED_AUTHENTICATION_REQUIRED".to_owned()],
                        application_audit_ref: None,
                    });
                }
                _ => {}
            }
            self.execute(context, request).await
        }
        async fn execute(
            &self,
            context: GraphqlRequestContext,
            request: ToolGraphqlRequest,
        ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(ToolExecutionError::Execution);
            }
            let subject = context
                .downcast_ref::<String>()
                .ok_or(ToolExecutionError::RequestContext)?;
            if request.document.contains(" CreateRecord(") {
                self.completed.fetch_add(1, Ordering::SeqCst);
                return Ok(ToolGraphqlResponse {
                    data: json!({"CreateRecord": {
                        "recordId": "generated-record-1",
                        "subject": subject,
                    }}),
                    error_codes: Vec::new(),
                    application_audit_ref: Some("application-audit-automatic-1".to_owned()),
                });
            }
            if request.document.contains(" GeneratedRecord(") {
                self.completed.fetch_add(1, Ordering::SeqCst);
                return Ok(ToolGraphqlResponse {
                    data: json!({"GeneratedRecord": {
                        "recordId": request.variables.get("v0"),
                        "subject": subject,
                    }}),
                    error_codes: Vec::new(),
                    application_audit_ref: Some("application-audit-generated-read-1".to_owned()),
                });
            }
            let data = if request.document.contains(" updateRecord(") {
                self.completed.fetch_add(1, Ordering::SeqCst);
                json!({"updateRecord": {
                    "subject": subject,
                    "recordId": request.variables.get("recordId"),
                }})
            } else {
                json!({"record": {
                    "subject": subject,
                    "recordId": request.variables.get("recordId"),
                }})
            };
            Ok(ToolGraphqlResponse {
                data,
                error_codes: Vec::new(),
                application_audit_ref: Some("application-audit-1".to_owned()),
            })
        }
    }

    struct AllowTools(Arc<AtomicUsize>);

    struct RecordIdPreviewAuthorizer(Arc<AtomicBool>);

    struct ResultOnlyPreviewAuthorizer;

    fn project_record_id(
        request: &ToolGraphqlRequest,
        result: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let result_id = result
            .get("record")
            .and_then(|record| record.get("recordId"));
        (result_id == request.variables.get("recordId")).then(|| {
            json!({"record": {
                "recordId": result_id.cloned().unwrap_or_default(),
            }})
        })
    }

    #[async_trait]
    impl AiToolResultPreviewAuthorizer for RecordIdPreviewAuthorizer {
        async fn authorize_and_project_arguments(
            &self,
            _principal: &ResolvedPrincipal,
            _scope: &AiScope,
            _descriptor: &AiToolDescriptor,
            arguments: &serde_json::Value,
        ) -> Result<Option<serde_json::Value>, AiError> {
            Ok(self.0.load(Ordering::SeqCst).then(|| arguments.clone()))
        }

        async fn authorize_and_project(
            &self,
            _principal: &ResolvedPrincipal,
            _scope: &AiScope,
            _descriptor: &AiToolDescriptor,
            request: &ToolGraphqlRequest,
            result: &serde_json::Value,
        ) -> Result<Option<serde_json::Value>, AiError> {
            if !self.0.load(Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(project_record_id(request, result))
        }
    }

    #[async_trait]
    impl AiToolResultPreviewAuthorizer for ResultOnlyPreviewAuthorizer {
        async fn authorize_and_project(
            &self,
            _principal: &ResolvedPrincipal,
            _scope: &AiScope,
            _descriptor: &AiToolDescriptor,
            request: &ToolGraphqlRequest,
            result: &serde_json::Value,
        ) -> Result<Option<serde_json::Value>, AiError> {
            Ok(project_record_id(request, result))
        }
    }

    #[async_trait]
    impl AiToolAuthorizationPolicy for AllowTools {
        async fn authorize(
            &self,
            principal: &ResolvedPrincipal,
            _scope: &AiScope,
            _descriptor: &AiToolDescriptor,
            _variables: &serde_json::Value,
        ) -> AiToolAuthorizationDecision {
            if _variables["recordId"] == "preflight-denied" {
                return AiToolAuthorizationDecision::deny(
                    "test_permission_denied",
                    "tool-policy-v1",
                );
            }
            if _variables["recordId"] == "mfa" {
                return AiToolAuthorizationDecision::require_authentication(
                    "fresh_mfa_required",
                    "tool-policy-v1",
                );
            }
            if self.0.load(Ordering::SeqCst) == 0 {
                return AiToolAuthorizationDecision::deny("test_read_denied", "tool-policy-v0");
            }
            if _descriptor.id.as_str() == "records.automatic" && _variables["recordId"] == "review"
            {
                return AiToolAuthorizationDecision::require_one_shot(
                    "test_review_required",
                    format!("tool-policy-v{}", self.0.load(Ordering::SeqCst)),
                    format!(
                        "auth-state:{}:v{}",
                        principal.principal().subject(),
                        self.0.load(Ordering::SeqCst)
                    ),
                );
            }
            AiToolAuthorizationDecision::allow(
                "test_read_allowed",
                format!("tool-policy-v{}", self.0.load(Ordering::SeqCst)),
                format!(
                    "auth-state:{}:v{}",
                    principal.principal().subject(),
                    self.0.load(Ordering::SeqCst)
                ),
            )
        }
    }

    struct AllowApprovals;

    #[async_trait]
    impl AiApprovalAccessPolicy for AllowApprovals {
        async fn can_access_approval(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _session_id: AiSessionId,
            _action: AiApprovalAction,
        ) -> bool {
            true
        }
    }

    struct PreviewBuilder;

    #[async_trait]
    impl AiCanonicalActionPreviewBuilder for PreviewBuilder {
        async fn build_preview(
            &self,
            _principal: &ResolvedPrincipal,
            _descriptor: &AiToolDescriptor,
            request: &ToolGraphqlRequest,
        ) -> Result<AiCanonicalActionPreview, AiError> {
            // The generated `CreateRecord` fixture names its new record by
            // its subject.
            let record_id = request
                .variables
                .get("recordId")
                .or_else(|| request.variables.pointer("/v0/subject"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| AiError::InvalidInput("record ID is missing".to_owned()))?;
            Ok(AiCanonicalActionPreview {
                action_kind: "record_update".to_owned(),
                title: "Update one authorized record".to_owned(),
                targets: vec![AiApprovalResourceBinding {
                    resource_type: "record".to_owned(),
                    resource_id: record_id.to_owned(),
                    expected_version: "record-version-1".to_owned(),
                }],
                details: json!({"recordId": record_id, "change": "test_update"}),
            })
        }
    }

    struct ProtectionPolicy;

    #[async_trait]
    impl AiContentProtectionPolicyResolver for ProtectionPolicy {
        async fn resolve(
            &self,
            _principal: &AuthPrincipal,
            scope: &AiScope,
        ) -> Result<AiContentProtectionPolicy, AiError> {
            Ok(AiContentProtectionPolicy {
                scope: scope.clone(),
                mode: AiContentProtectionMode::DatabaseManaged,
                key_policy_reference: None,
                version: 1,
                ready: true,
            })
        }
    }

    struct FailAudit;

    #[async_trait]
    impl AiEgressDecisionAudit for FailAudit {
        async fn record(
            &self,
            _manifest: &AiEgressManifest,
            _decision: &AiEgressDecision,
        ) -> Result<(), AiError> {
            Err(AiError::PersistenceFailed)
        }
    }

    struct PreflightAuditFailure(fn() -> AiError);

    #[async_trait]
    impl AiEgressDecisionAudit for PreflightAuditFailure {
        async fn record(
            &self,
            _manifest: &AiEgressManifest,
            _decision: &AiEgressDecision,
        ) -> Result<(), AiError> {
            Err((self.0)())
        }
    }

    #[cfg(feature = "provider-openai-core")]
    struct RevokeAccessAfterAudit {
        audit: Arc<OrmAiEgressDecisionAudit>,
        access_allowed: Arc<AtomicBool>,
    }

    #[cfg(feature = "provider-openai-core")]
    #[async_trait]
    impl AiEgressDecisionAudit for RevokeAccessAfterAudit {
        async fn record(
            &self,
            manifest: &AiEgressManifest,
            decision: &AiEgressDecision,
        ) -> Result<(), AiError> {
            self.audit.record(manifest, decision).await?;
            self.access_allowed.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    struct RejectLiveSink;

    #[async_trait]
    impl AiLiveDeltaSink for RejectLiveSink {
        async fn persist_batch(
            &self,
            _lease: &AiRunLease,
            _context: &AiLiveDeltaPersistenceContext,
            _batch: &AiLiveDeltaBatch,
        ) -> Result<(), AiError> {
            Err(AiError::PersistenceFailed)
        }
    }

    #[derive(Default)]
    struct RecordingFailureSink(std::sync::Mutex<Vec<AiProviderFailureCategory>>);

    impl AiProviderFailureDiagnosticSink for RecordingFailureSink {
        fn record(&self, category: AiProviderFailureCategory) {
            self.0
                .lock()
                .expect("failure diagnostic test lock should remain available")
                .push(category);
        }
    }

    struct RejectingRebindService(std::sync::Mutex<Option<AiProviderSessionRebindAuthorization>>);

    #[async_trait]
    impl AiProviderSessionService for RejectingRebindService {
        async fn inspect_for_run(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Option<AiProviderSessionBindingView>, AiError> {
            Ok(None)
        }

        async fn disposition_for_run(
            &self,
            _lease: &AiRunLease,
            _planned: &AiProviderSessionTurnPlan,
        ) -> Result<AiProviderSessionRunDisposition, AiError> {
            self.0
                .lock()
                .map_err(|_| AiError::PersistenceFailed)?
                .take()
                .map(Box::new)
                .map(AiProviderSessionRunDisposition::RebindAllowed)
                .ok_or(AiError::Conflict)
        }

        async fn bind_for_run(
            &self,
            _lease: &AiRunLease,
            _request: AiProviderSessionBindRequest,
        ) -> Result<AiProviderSessionClaim, AiError> {
            Err(AiError::Conflict)
        }

        async fn rebind_for_run(
            &self,
            _lease: &AiRunLease,
            _authorization: AiProviderSessionRebindAuthorization,
            _request: AiProviderSessionBindRequest,
        ) -> Result<AiProviderSessionClaim, AiError> {
            Err(AiError::Conflict)
        }

        async fn claim_for_run(
            &self,
            _lease: &AiRunLease,
            _expected: &AiProviderSessionDescriptor,
            _expected_transcript_fingerprint: &str,
        ) -> Result<AiProviderSessionClaim, AiError> {
            Err(AiError::Conflict)
        }

        async fn open_for_run(
            &self,
            _lease: &AiRunLease,
            _claim: &AiProviderSessionClaim,
        ) -> Result<AiOpenedProviderSession, AiError> {
            Err(AiError::Conflict)
        }

        async fn heartbeat(
            &self,
            _lease: &AiRunLease,
            _claim: &AiProviderSessionClaim,
        ) -> Result<AiProviderSessionClaim, AiError> {
            Err(AiError::Conflict)
        }

        async fn commit_turn(
            &self,
            _lease: &AiRunLease,
            _claim: &AiProviderSessionClaim,
            _commit: AiProviderSessionCommit,
        ) -> Result<AiProviderSessionBindingView, AiError> {
            Err(AiError::Conflict)
        }

        async fn require_cleanup(
            &self,
            _claim: &AiProviderSessionClaim,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            Err(AiError::Conflict)
        }

        async fn claim_cleanup(
            &self,
            _worker_id: &str,
        ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError> {
            Ok(None)
        }

        async fn open_for_cleanup(
            &self,
            _claim: &AiProviderSessionCleanupClaim,
            _policy: &AiContentProtectionPolicy,
        ) -> Result<AiProviderSessionDeletionRequest, AiError> {
            Err(AiError::Conflict)
        }

        async fn complete_cleanup(
            &self,
            _claim: &AiProviderSessionCleanupClaim,
            _proof: AiProviderSessionAbsenceProof,
        ) -> Result<(), AiError> {
            Err(AiError::Conflict)
        }

        async fn schedule_cleanup_retry(
            &self,
            _claim: &AiProviderSessionCleanupClaim,
            _delay: Duration,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            Err(AiError::Conflict)
        }
    }

    struct ExactAttachmentResolver {
        bytes: Arc<[u8]>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AiProviderAttachmentResolver for ExactAttachmentResolver {
        async fn resolve_for_provider(
            &self,
            _principal: &ResolvedPrincipal,
            _session_id: AiSessionId,
            _scope: &AiScope,
            request: &AiProviderAttachmentRequest,
        ) -> Result<AiResolvedProviderAttachment, AiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            AiResolvedProviderAttachment::new(
                request.clone(),
                "provider-test.png",
                self.bytes.clone(),
            )
        }
    }

    struct TestUsageAccounting;

    #[async_trait]
    impl AiProviderUsageAccounting for TestUsageAccounting {
        async fn settle(
            &self,
            observation: &AiProviderUsageObservation,
        ) -> Result<AiBudgetAmounts, AiError> {
            if observation.pricing_policy_version() != "test-pricing-v1" {
                return Err(AiError::InvalidConfiguration(
                    "unknown test pricing version".to_owned(),
                ));
            }
            Ok(AiBudgetAmounts {
                input_tokens: observation.input_tokens(),
                output_tokens: observation.output_tokens(),
                tool_units: observation
                    .builtin_usage()
                    .web_search_calls()
                    .checked_add(observation.builtin_usage().file_search_calls())
                    .ok_or_else(|| {
                        AiError::InvalidConfiguration("test tool-unit overflow".to_owned())
                    })?,
                image_units: 0,
                cost_microunits: 42,
                runs: 1,
            })
        }
    }

    fn test_rules(scope: AiScope) -> AiResolvedRuleSet {
        test_rules_with_fingerprint(scope, '2')
    }

    fn test_rules_with_fingerprint(scope: AiScope, fingerprint: char) -> AiResolvedRuleSet {
        let applied_layers = vec![AiAppliedRuleLayer {
            scope: scope.clone(),
            row_version: i64::from(
                fingerprint
                    .to_digit(16)
                    .expect("test fingerprint marker should be hexadecimal"),
            ),
        }];
        AiResolvedRuleSet::new(
            scope,
            AiRuleConstraints {
                enabled: true,
                maximum_classification: DataClassification::Restricted,
                maximum_tool_maturity: ToolMaturity::SupervisedWrite,
                approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
                allowed_tool_fingerprints: None,
                allowed_provider_kinds: None,
                allowed_provider_capabilities: None,
                allow_provider_retention: true,
                allow_byok: true,
                budget: AiRuleBudgetCeilings {
                    maximum_steps: Some(32),
                    maximum_duration_seconds: Some(3_600),
                    maximum_output_tokens: Some(100_000),
                    maximum_cost_microunits: Some(100_000_000),
                    maximum_provider_calls: Some(16),
                    maximum_tool_units: Some(1_000),
                    maximum_web_search_calls: Some(4),
                    maximum_image_units: Some(1_000),
                },
            },
            applied_layers,
        )
        .expect("test rules should validate")
    }

    fn test_rule_checkpoint(
        scope: &AiScope,
        results: &[&AiProviderCallResult],
        total_tool_calls: usize,
    ) -> (AiResolvedRuleSet, AiRuleRunUsage) {
        let resolution =
            AiAgentRuleResolution::new(test_rules(scope.clone()), OffsetDateTime::now_utc())
                .expect("test rules should resolve");
        let mut usage = AiRuleRunUsage::default();
        for result in results {
            usage = usage
                .accept_provider_with_web_searches(result.usage(), 0, &resolution)
                .expect("provider usage should fit test rules");
        }
        usage = usage
            .accept_tool_calls(total_tool_calls, &resolution)
            .expect("tool steps should fit test rules");
        (resolution.rules().clone(), usage)
    }

    #[derive(Default)]
    struct TestRuleResolver {
        fingerprint_version: AtomicUsize,
        renew_during_adoption: std::sync::Mutex<Option<OrmAiRunService>>,
        renewed_lease: std::sync::Mutex<Option<AiRunLease>>,
    }

    #[async_trait]
    impl AiAgentRuleResolver for TestRuleResolver {
        async fn resolve_rules(
            &self,
            lease: &AiRunLease,
            scope: &AiScope,
        ) -> Result<AiAgentRuleResolution, AiError> {
            let service = self.renew_during_adoption.lock().unwrap().take();
            if let Some(service) = service {
                let renewed = service.heartbeat(lease).await?;
                *self.renewed_lease.lock().unwrap() = Some(renewed);
            }
            let rules = test_rules_with_fingerprint(
                scope.clone(),
                if self.fingerprint_version.load(Ordering::SeqCst) == 0 {
                    '2'
                } else {
                    '3'
                },
            );
            AiAgentRuleResolution::new(rules, OffsetDateTime::now_utc())
        }
    }

    struct CompactionAdmissionResolver {
        admitted: AtomicBool,
        provider: std::sync::Mutex<Arc<dyn crate::AiProvider>>,
        expire_during_admission: std::sync::Mutex<Option<FixedClock>>,
    }

    #[async_trait]
    impl crate::AiSessionExecutionSelectionResolver for CompactionAdmissionResolver {
        async fn resolve(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            requested: Option<&crate::AiSessionExecutionSelectionInput>,
        ) -> Result<crate::AiSessionExecutionSelection, AiError> {
            let requested = requested.ok_or(AiError::SessionExecutionUnavailable)?;
            if !self.admitted.load(Ordering::SeqCst) {
                return Err(AiError::SessionExecutionUnavailable);
            }
            let clock = self.expire_during_admission.lock().unwrap().take();
            if let Some(clock) = clock {
                tokio::task::yield_now().await;
                clock.advance_seconds(3600);
            }
            crate::AiSessionExecutionSelection::new(
                requested.provider.into(),
                requested.profile_id.clone(),
                requested.model.clone(),
                requested.reasoning_effort,
            )
        }

        fn compaction_provider(
            &self,
            _: &crate::AiSessionExecutionSelection,
        ) -> Option<Arc<dyn crate::AiProvider>> {
            Some(self.provider.lock().unwrap().clone())
        }
    }

    struct CompactionSelectionReader {
        selection: crate::AiSessionExecutionSelection,
        durable: crate::OrmAiRunExecutionSelectionReader,
    }

    #[async_trait]
    impl crate::AiRunExecutionSelectionReader for CompactionSelectionReader {
        async fn selection_for_run(
            &self,
            _: &AiRunLease,
        ) -> Result<crate::AiSessionExecutionSelection, AiError> {
            Ok(self.selection.clone())
        }

        async fn verify_compaction_fence(
            &self,
            lease: &AiRunLease,
            selection: &crate::AiSessionExecutionSelection,
        ) -> Result<(), AiError> {
            crate::AiRunExecutionSelectionReader::verify_compaction_fence(
                &self.durable,
                lease,
                selection,
            )
            .await
        }
    }

    struct Fixture {
        database: Database<SqliteBackend>,
        runtime: Arc<AiRuntime>,
        run_service: OrmAiRunService,
        budget_service: Arc<OrmAiBudgetService>,
        audit: Arc<OrmAiEgressDecisionAudit>,
        principal: AuthPrincipal,
        mock: MockProvider,
        lease: AiRunLease,
        scope: AiScope,
        tool_policy_version: Arc<AtomicUsize>,
        fail_execution: Arc<AtomicBool>,
        refusal: Arc<AtomicUsize>,
        completed_executions: Arc<AtomicUsize>,
        principal_resolutions: Arc<AtomicUsize>,
        compaction_admission: Arc<CompactionAdmissionResolver>,
        generated_query_id: Option<AiToolId>,
        generated_query_fingerprint: Option<String>,
        generated_target_policy: AiGeneratedGraphqlTargetPolicySet,
        automatic_mutation_id: Option<AiToolId>,
        automatic_mutation_fingerprint: Option<String>,
        mutation_catalog: Option<(GraphqlSemanticCatalog, AiGraphqlMutationCapabilityCatalog)>,
    }

    const GENERATED_QUERY_SDL: &str = r#"
        schema { query: Query }
        type Query { GeneratedRecord(recordId: ID!): Record! }
        type Record { recordId: ID!, subject: String! }
    "#;

    const GENERATED_MUTATION_SDL: &str = r#"
        schema { query: Query, mutation: Mutation }
        type Query { health: Boolean! }
        type Mutation { CreateRecord(input: RecordInput!): Record! }
        input RecordInput { subject: String! }
        type Record { recordId: ID!, subject: String! }
    "#;

    fn generated_mutation_catalog(
        execution_policy: AiMutationExecutionPolicy,
    ) -> (GraphqlSemanticCatalog, AiGraphqlMutationCapabilityCatalog) {
        let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
            field_name: field_name.to_owned(),
            description: format!("Reviewed public {field_name}."),
            type_ref: GraphqlSemanticTypeRef::named(
                scalar_name,
                GraphqlSemanticTypeKind::Scalar,
                false,
            ),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: false,
        };
        let entity = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Record".to_owned(),
            description: "A reviewed application record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            "CreateRecord",
            "Create one reviewed application record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Reviewed record input.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "RecordInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("test mutation semantics should validate")
        .with_ai_mutation_execution(execution_policy)
        .expect("mutation classification should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [entity],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("test mutation catalogue should validate");
        let catalog = AiGraphqlMutationCapabilityCatalog::compile_with_options(
            "generated",
            GraphqlExecutionTargetId::parse("generated-application")
                .expect("generated target should validate"),
            GENERATED_MUTATION_SDL,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                crate::AiCustomInputDisclosure::new()
                    .with_exportable_field("RecordInput", "subject")
                    .expect("handwritten input field should be declared"),
            ),
        )
        .expect("automatic mutation capabilities should compile");
        (semantics, catalog)
    }

    fn generated_query_catalog() -> (GraphqlSemanticCatalog, AiGraphqlQueryCapabilityCatalog) {
        generated_query_catalog_for_sdl(GENERATED_QUERY_SDL)
    }

    fn generated_query_catalog_for_sdl(
        finished_sdl: &str,
    ) -> (GraphqlSemanticCatalog, AiGraphqlQueryCapabilityCatalog) {
        let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
            field_name: field_name.to_owned(),
            description: format!("Reviewed public {field_name}."),
            type_ref: GraphqlSemanticTypeRef::named(
                scalar_name,
                GraphqlSemanticTypeKind::Scalar,
                false,
            ),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: false,
        };
        let entity = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Record".to_owned(),
            description: "A reviewed application record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "GeneratedRecord",
            "Read one reviewed application record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "recordId".to_owned(),
                description: "Reviewed record identifier.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ID",
                    GraphqlSemanticTypeKind::Scalar,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("test query semantics should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [entity],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("test query catalogue should validate");
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "generated-read",
            GraphqlExecutionTargetId::parse("generated-read-application")
                .expect("generated read target should validate"),
            finished_sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("generated query capabilities should compile");
        (semantics, catalog)
    }

    fn generated_subscription_catalog() -> AiGraphqlSubscriptionCapabilityCatalog {
        let scalar = |field_name: &str| GraphqlSemanticFieldMetadata {
            field_name: field_name.to_owned(),
            description: format!("Reviewed public {field_name}."),
            type_ref: GraphqlSemanticTypeRef::named(
                "String",
                GraphqlSemanticTypeKind::Scalar,
                false,
            ),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: true,
        };
        let entity = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Record".to_owned(),
            description: "A reviewed replayable record event.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![scalar("recordId"), scalar("subject")].into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "RecordChanged",
            "Observe reviewed record changes.",
            Vec::new(),
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("test subscription semantics should validate")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: vec![GraphqlSubscriptionConditionField {
                field_name: "recordId".to_owned(),
                operators: vec![GraphqlSubscriptionConditionOperator::Equal],
            }],
        })
        .expect("test replayable subscription should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [entity],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("test subscription catalogue should validate");
        AiGraphqlSubscriptionCapabilityCatalog::compile(
            "generated-subscription",
            GraphqlExecutionTargetId::parse("generated-subscription-application")
                .expect("subscription target should validate"),
            "schema { query: Query, subscription: Subscription }\n\
             type Query { health: Boolean! }\n\
             type Subscription { RecordChanged: Record! }\n\
             type Record { recordId: String!, subject: String! }",
            &semantics,
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("test subscription capabilities should compile")
    }

    #[tokio::test]
    async fn claim_heartbeat_wait_keeps_inline_turn_polled_and_holds_the_fence() {
        let fixture = fixture(Vec::new()).await;
        let lease = Arc::new(Mutex::new(fixture.lease.clone()));
        let inline_lease = lease.clone();
        let turn = async move {
            let guard = inline_lease.lock().await;
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            drop(guard);
            std::future::pending::<()>().await;
        };
        tokio::pin!(turn);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::select! {
                () = &mut turn => panic!("provider must still be active at renewal"),
                guard = lease_after_delay(&lease, std::time::Duration::from_millis(1)) => {
                    assert_eq!(guard.run_id(), fixture.lease.run_id());
                    assert!(lease.try_lock().is_err(), "renewal must retain the fence");
                }
            }
        })
        .await
        .expect("claim heartbeat must keep polling the inline lease owner");
        assert!(lease.try_lock().is_ok());
    }

    #[tokio::test]
    async fn live_flush_keeps_inline_lease_owner_polled_and_drops_waiter_on_completion() {
        let fixture = fixture(Vec::new()).await;
        let lease = Arc::new(Mutex::new(fixture.lease.clone()));
        let inline_lease = lease.clone();
        let mut stream: crate::ProviderEventStream = Box::pin(async_stream::stream! {
            let guard = inline_lease.lock().await;
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            drop(guard);
            yield Ok(ProviderEvent::ResponseCompleted { response_id: None });
        });
        let poll = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                match next_live_provider_event(
                    &mut stream,
                    &lease,
                    std::time::Duration::from_millis(1),
                )
                .await
                {
                    LiveProviderPoll::Event(event) => break event,
                    LiveProviderPoll::Flush(_) => {}
                }
            }
        })
        .await
        .expect("flush timer must keep polling its inline lease owner");
        assert!(matches!(
            poll,
            Some(Ok(ProviderEvent::ResponseCompleted { .. }))
        ));
        assert!(
            lease.try_lock().is_ok(),
            "losing maintenance waiter must be dropped"
        );
        // Once the provider is idle, maintenance must still run normally.
        let mut pending: crate::ProviderEventStream = Box::pin(futures::stream::pending());
        assert!(matches!(
            next_live_provider_event(&mut pending, &lease, std::time::Duration::from_millis(1))
                .await,
            LiveProviderPoll::Flush(_)
        ));
    }

    async fn fixture(events: Vec<ProviderEvent>) -> Fixture {
        fixture_with_provider(MockProvider::new(events)).await
    }

    async fn fixture_with_event_batches(
        batches: impl IntoIterator<Item = Vec<ProviderEvent>>,
    ) -> Fixture {
        fixture_with_provider(MockProvider::new(Vec::new()).with_event_batches(batches)).await
    }

    async fn fixture_with_provider(mock: MockProvider) -> Fixture {
        fixture_with_provider_and_access(mock, Arc::new(AllowAccess)).await
    }

    async fn fixture_with_provider_and_access(
        mock: MockProvider,
        access_policy: Arc<dyn AiAccessPolicy>,
    ) -> Fixture {
        fixture_with_provider_access_and_static_tools(mock, access_policy, true).await
    }

    async fn approval_required_mutation_fixture() -> Fixture {
        fixture_with_optional_provider_and_automatic_static_with_start(
            MockProvider::new(Vec::new()),
            Arc::new(AllowAccess),
            Some(AiMutationExecutionPolicy::ApprovalRequired),
            None,
            false,
            true,
        )
        .await
    }

    async fn automatic_mutation_fixture() -> Fixture {
        fixture_with_provider_access_and_static_tools(
            MockProvider::new(Vec::new()),
            Arc::new(AllowAccess),
            false,
        )
        .await
    }

    async fn fixture_with_provider_access_and_static_tools(
        mock: MockProvider,
        access_policy: Arc<dyn AiAccessPolicy>,
        include_static_tools: bool,
    ) -> Fixture {
        fixture_with_optional_provider(mock, access_policy, include_static_tools, None).await
    }

    async fn fixture_with_optional_provider(
        mock: MockProvider,
        access_policy: Arc<dyn AiAccessPolicy>,
        include_static_tools: bool,
        provider: Option<Arc<dyn crate::AiProvider>>,
    ) -> Fixture {
        fixture_with_optional_provider_and_automatic_static(
            mock,
            access_policy,
            include_static_tools,
            provider,
            false,
        )
        .await
    }

    async fn fixture_with_optional_provider_and_automatic_static(
        mock: MockProvider,
        access_policy: Arc<dyn AiAccessPolicy>,
        include_static_tools: bool,
        provider: Option<Arc<dyn crate::AiProvider>>,
        automatic_static: bool,
    ) -> Fixture {
        fixture_with_optional_provider_and_automatic_static_with_start(
            mock,
            access_policy,
            (!include_static_tools).then_some(AiMutationExecutionPolicy::Automatic),
            provider,
            automatic_static,
            true,
        )
        .await
    }

    async fn fixture_with_optional_provider_and_automatic_static_with_start(
        mock: MockProvider,
        access_policy: Arc<dyn AiAccessPolicy>,
        generated_mutation_policy: Option<AiMutationExecutionPolicy>,
        provider: Option<Arc<dyn crate::AiProvider>>,
        automatic_static: bool,
        start: bool,
    ) -> Fixture {
        fixture_with_tools_and_egress(
            mock,
            access_policy,
            generated_mutation_policy,
            provider,
            automatic_static,
            start,
            None,
        )
        .await
    }

    const STATIC_TOOL_SDL: &str = r#"
type Query { record(id: ID!): Record }
type Mutation { updateRecord(id: ID!): Record! }
type Record { recordId: ID!, subject: String! }
"#;

    fn fixture_with_tools_and_egress(
        mock: MockProvider,
        access_policy: Arc<dyn AiAccessPolicy>,
        generated_mutation_policy: Option<AiMutationExecutionPolicy>,
        provider: Option<Arc<dyn crate::AiProvider>>,
        automatic_static: bool,
        start: bool,
        custom_tools_and_egress: Option<(AiToolCatalog, Arc<dyn AiEgressPolicy>)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Fixture> + Send>> {
        // Build the fixture future on the heap so thin forwarding wrappers do
        // not repeat its unoptimized poll frame across the 1 MiB stack guard.
        crate::orm_support::heap_future(move || async move {
            let include_static_tools = generated_mutation_policy.is_none() || automatic_static;
            let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
                .await
                .expect("in-memory SQLite should open");
            let module = AiSchemaModule;
            let migration = database
                .schema()
                .plan_migration_to_entities(
                    "provider-call-test-v1",
                    "Provider call executor test",
                    module.entities(),
                )
                .await
                .expect("AI schema should plan");
            database
                .schema()
                .apply_migration(&migration, ApplyOptions::default())
                .await
                .expect("AI schema should apply");
            crate::orm_runtime_recovery::open_test_epoch(&database).await;

            // The supervised fixture tool is HighImpact, so its approvals always
            // need recent MFA. The fixture principal has just completed it.
            let authenticated_at =
                OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp())
                    .expect("current second should be representable");
            let assurance = agql_auth::SessionAssurance::new(
                authenticated_at,
                ["otp", "pwd"],
                Some("urn:test:loa:2".to_owned()),
                Some("test".to_owned()),
                agql_auth::MfaAcceptance::Satisfied,
            )
            .expect("test assurance should validate");
            let principal = AuthPrincipal::from(
                AuthUser::new("provider-user".to_owned(), Uuid::new_v4())
                    .with_session(SessionContext::default().with_assurance(assurance))
                    .with_token_claims(AccessTokenMetadata {
                        expires_at: Some(
                            time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                        ),
                        tenant_id: Some("provider-tenant".to_owned()),
                        auth_time: Some(authenticated_at.unix_timestamp()),
                        amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                        acr: Some("urn:test:loa:2".to_owned()),
                        ..AccessTokenMetadata::default()
                    }),
            );
            let scope = AiScope::new("tenant", "provider-tenant").with_tenant_id("provider-tenant");
            let session_id = AiSessionId::new();
            let run_id = AiRunId::new();
            let now = OffsetDateTime::now_utc();
            AiSessionRecord::insert(
                &database,
                CreateAiSessionRecordInput {
                    execution_selection: None,
                    id: session_id.0,
                    owner_principal_kind: "user".to_owned(),
                    owner_subject: principal.subject().to_owned(),
                    tenant_id: scope.tenant_id.clone(),
                    scope_kind: scope.kind.clone(),
                    scope_id: scope.id.clone(),
                    title: "Provider call test".to_owned(),
                    title_revision: 0,
                    title_source: "default".to_owned(),
                    state: "active".to_owned(),
                    stream_head: 0,
                    message_head: 0,
                    last_activity_at: now.unix_timestamp(),
                    archived_at: None,
                    deleted_at: None,
                },
            )
            .await
            .expect("test session should insert");
            AiRunRecord::insert(
                &database,
                CreateAiRunRecordInput {
                    recovery_epoch_id: None,
                    execution_selection: None,
                    id: run_id.0,
                    session_id: session_id.0,
                    input_message_id: Uuid::new_v4(),
                    principal_reference: serde_json::to_value(principal.reference())
                        .expect("principal reference should serialize"),
                    state: AiRunState::Queued.as_str().to_owned(),
                    attempt_id: None,
                    lease_owner: None,
                    lease_generation: 0,
                    lease_expires_at: None,
                    lease_heartbeat_at: None,
                    retry_count: 0,
                    next_attempt_at: Some(now.unix_timestamp()),
                    error_code: None,
                    latest_checkpoint_id: None,
                    cancellation_request_id: None,
                    cancellation_requested_at: None,
                    recovery_examined_at: 0,
                },
            )
            .await
            .expect("test run should insert");
            AiBudgetPolicyRecord::insert(
                &database,
                CreateAiBudgetPolicyRecordInput {
                    id: uuid::Uuid::new_v4(),
                    provisioned_by: None,
                    scope_key: crate::ai_scope_key(&scope),
                    scope_kind: scope.kind.clone(),
                    scope_id: scope.id.clone(),
                    tenant_id: scope.tenant_id.clone(),
                    principal_kind: None,
                    principal_subject: None,
                    interval_kind: "day".to_owned(),
                    maximum_input_tokens: Some(10_000),
                    maximum_output_tokens: Some(10_000),
                    maximum_tool_units: Some(100),
                    maximum_image_units: Some(100),
                    maximum_cost_microunits: Some(1_000_000),
                    maximum_runs: Some(100),
                    enabled: true,
                },
            )
            .await
            .expect("test budget policy should insert");

            let clock: Arc<dyn Clock> = Arc::new(SystemClock);
            let run_limits =
                AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                    .expect("test run limits should validate");
            let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
            let lease = run_service
                .claim_next("provider-worker")
                .await
                .expect("test run should claim")
                .expect("test run should be eligible");
            let lease = if start {
                run_service
                    .start(&lease)
                    .await
                    .expect("test run should start")
            } else {
                lease
            };

            let budget_limits = AiBudgetServiceLimits::new(
                AiBudgetAmounts {
                    input_tokens: 10_000,
                    output_tokens: 10_000,
                    tool_units: 100,
                    image_units: 100,
                    cost_microunits: 1_000_000,
                    runs: 1,
                },
                Duration::minutes(5),
                Duration::seconds(30),
                16,
                8,
            )
            .expect("test budget limits should validate");
            let budget_service = Arc::new(OrmAiBudgetService::new(
                database.clone(),
                clock,
                budget_limits,
            ));
            let audit = Arc::new(OrmAiEgressDecisionAudit::new(database.clone()));
            let document =
                "query Record($recordId: ID!) { record(id: $recordId) { recordId subject } }";
            let disclosure = AiDisclosureSchema::new(
                "record-v1",
                AiDisclosureShape::object(
                    AiDisclosureRule::exportable(DataClassification::Internal),
                    [(
                        "record".to_owned(),
                        AiDisclosureShape::object(
                            AiDisclosureRule::exportable(DataClassification::Internal),
                            [
                                (
                                    "recordId".to_owned(),
                                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                        DataClassification::Internal,
                                    )),
                                ),
                                (
                                    "subject".to_owned(),
                                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                        DataClassification::Internal,
                                    )),
                                ),
                            ],
                        ),
                    )],
                ),
            )
            .expect("tool disclosure should validate");
            let contract = GraphqlOperationContract::new(
                GraphqlExecutionTargetId::parse("local-application")
                    .expect("target ID should parse"),
                crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
                "Record",
                document,
                "record-projection-v1",
                disclosure.fingerprint().to_owned(),
            )
            .expect("tool contract should validate");
            let descriptor = AiToolDescriptor::new(
                "records.read",
                "Read one authorized record",
                AiToolOperationKind::Query,
                document,
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "properties": {"recordId": {"type": "string"}},
                    "required": ["recordId"],
                    "additionalProperties": false
                }),
            )
            .expect("tool descriptor should validate")
            .with_result_projection("record-projection-v1")
            .with_graphql_contract(contract)
            .with_browser_result_preview(
                AiBrowserResultPreviewPolicy::new(4_096, 10, 4, DataClassification::Internal)
                    .expect("preview limits should validate"),
            );
            let mut tool_catalog = AiToolCatalog::new();
            if include_static_tools {
                tool_catalog
                    .register_with_disclosure(STATIC_TOOL_SDL, descriptor, disclosure)
                    .expect("tool should register");
            }
            let write_document = "mutation UpdateRecord($recordId: ID!) { updateRecord(id: $recordId) { recordId subject } }";
            let write_disclosure = AiDisclosureSchema::new(
                "record-update-v1",
                AiDisclosureShape::object(
                    AiDisclosureRule::exportable(DataClassification::Internal),
                    [(
                        "updateRecord".to_owned(),
                        AiDisclosureShape::object(
                            AiDisclosureRule::exportable(DataClassification::Internal),
                            [
                                (
                                    "recordId".to_owned(),
                                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                        DataClassification::Internal,
                                    )),
                                ),
                                (
                                    "subject".to_owned(),
                                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                        DataClassification::Internal,
                                    )),
                                ),
                            ],
                        ),
                    )],
                ),
            )
            .expect("write disclosure should validate");
            let write_contract = GraphqlOperationContract::new(
                GraphqlExecutionTargetId::parse("local-application")
                    .expect("target ID should parse"),
                crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
                "UpdateRecord",
                write_document,
                "record-update-projection-v1",
                write_disclosure.fingerprint().to_owned(),
            )
            .expect("write contract should validate");
            let write_descriptor = AiToolDescriptor::new(
                "records.update",
                "Update one authorized record after exact approval",
                AiToolOperationKind::Mutation,
                write_document,
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "properties": {"recordId": {"type": "string"}},
                    "required": ["recordId"],
                    "additionalProperties": false
                }),
            )
            .expect("write descriptor should validate")
            .with_result_projection("record-update-projection-v1")
            .with_graphql_contract(write_contract)
            .with_maturity(ToolMaturity::SupervisedWrite)
            .with_risk(AiToolRisk::HighImpact, AiApprovalRule::OneShot);
            if automatic_static {
                let mut automatic = write_descriptor.clone();
                automatic.id = AiToolId::parse("records.automatic").unwrap();
                let automatic = automatic
                    .with_maturity(ToolMaturity::AutonomousWrite)
                    .with_risk(AiToolRisk::NonIdempotentWrite, AiApprovalRule::None);
                tool_catalog
                    .register_with_disclosure(STATIC_TOOL_SDL, automatic, write_disclosure.clone())
                    .unwrap();
            }
            if include_static_tools {
                tool_catalog
                    .register_with_disclosure(STATIC_TOOL_SDL, write_descriptor, write_disclosure)
                    .expect("supervised write should register");
            }
            let mut generated_target_policy = AiGeneratedGraphqlTargetPolicySet::new();
            let mut generated_query_id = None;
            let mut generated_query_fingerprint = None;
            let mut generated_query_schema_fingerprint = None;
            if include_static_tools {
                let (query_semantics, query_catalog) = generated_query_catalog();
                let generated_query = query_catalog
                    .capabilities()
                    .next()
                    .expect("one generated query should compile");
                generated_query_id = Some(generated_query.id().clone());
                generated_query_fingerprint = Some(generated_query.fingerprint().to_owned());
                generated_query_schema_fingerprint =
                    Some(query_catalog.finished_schema_fingerprint().to_owned());
                generated_target_policy
                    .bind(
                        AiGeneratedGraphqlTargetPolicyBinding::new(
                            generated_query.target_id().clone(),
                            query_catalog.finished_schema_fingerprint(),
                            query_semantics.fingerprint.clone(),
                        )
                        .expect("generated read target binding should validate")
                        .allow_queries(),
                    )
                    .expect("generated read target should bind once");
                tool_catalog
                    .register_query_capability_catalog(&query_catalog)
                    .expect("generated query catalogue should register");
            }
            let mut automatic_mutation_id = None;
            let mut automatic_mutation_fingerprint = None;
            let mut automatic_schema_fingerprint = None;
            let mutation_catalog = generated_mutation_policy.map(generated_mutation_catalog);
            if let Some((execution_policy, (mutation_semantics, mutation_catalog))) =
                generated_mutation_policy.zip(mutation_catalog.as_ref())
            {
                let automatic_mutation = mutation_catalog
                    .capabilities()
                    .next()
                    .expect("one automatic mutation should compile");
                automatic_mutation_id = Some(automatic_mutation.id().clone());
                automatic_mutation_fingerprint = Some(automatic_mutation.fingerprint().to_owned());
                automatic_schema_fingerprint =
                    Some(mutation_catalog.finished_schema_fingerprint().to_owned());
                let binding = AiGeneratedGraphqlTargetPolicyBinding::new(
                    automatic_mutation.target_id().clone(),
                    mutation_catalog.finished_schema_fingerprint(),
                    mutation_semantics.fingerprint.clone(),
                )
                .expect("generated target binding should validate");
                generated_target_policy
                    .bind(match execution_policy {
                        AiMutationExecutionPolicy::ApprovalRequired => {
                            binding.allow_approval_required_mutations()
                        }
                        _ => binding.allow_automatic_mutations(),
                    })
                    .expect("generated target should bind once");
                tool_catalog
                    .register_mutation_capability_catalog(mutation_catalog)
                    .expect("automatic mutation catalogue should register");
            }
            let mut targets = GraphqlExecutionTargetRegistry::new();
            targets
                .register(GraphqlExecutionTarget {
                    id: GraphqlExecutionTargetId::parse("local-application")
                        .expect("target ID should parse"),
                    class: GraphqlExecutionTargetClass::Local,
                    audience: None,
                    resource_type: None,
                    resource_id: None,
                    schema_fingerprint: crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
                })
                .expect("target should register");
            if let Some(schema_fingerprint) = automatic_schema_fingerprint {
                targets
                    .register(GraphqlExecutionTarget {
                        id: GraphqlExecutionTargetId::parse("generated-application")
                            .expect("generated target ID should parse"),
                        class: GraphqlExecutionTargetClass::Local,
                        audience: None,
                        resource_type: None,
                        resource_id: None,
                        schema_fingerprint,
                    })
                    .expect("generated target should register");
            }
            if let Some(schema_fingerprint) = generated_query_schema_fingerprint {
                targets
                    .register(GraphqlExecutionTarget {
                        id: GraphqlExecutionTargetId::parse("generated-read-application")
                            .expect("generated read target ID should parse"),
                        class: GraphqlExecutionTargetClass::Local,
                        audience: None,
                        resource_type: None,
                        resource_id: None,
                        schema_fingerprint,
                    })
                    .expect("generated read target should register");
            }
            let tool_policy_version = Arc::new(AtomicUsize::new(1));
            let refusal = Arc::new(AtomicUsize::new(0));
            let fail_execution = Arc::new(AtomicBool::new(false));
            let completed_executions = Arc::new(AtomicUsize::new(0));
            let principal_resolutions = Arc::new(AtomicUsize::new(0));
            let generated_authorization = AiGeneratedGraphqlAuthorizationPolicy::new(
                generated_target_policy.clone(),
                Arc::new(AllowTools(tool_policy_version.clone())),
            );
            let provider = provider.unwrap_or_else(|| Arc::new(mock.clone()));
            let compaction_admission = Arc::new(CompactionAdmissionResolver {
                admitted: AtomicBool::new(true),
                provider: std::sync::Mutex::new(provider.clone()),
                expire_during_admission: std::sync::Mutex::new(None),
            });
            let (tool_catalog, egress_policy) =
                custom_tools_and_egress.unwrap_or_else(|| (tool_catalog, Arc::new(AllowEgress)));
            // A replacement catalog may name a logical target the static fixture
            // did not register. Pin each one to the SDL its capabilities compiled.
            for (target_id, schema_fingerprint) in tool_catalog
                .query_capabilities()
                .map(|capability| {
                    (
                        capability.target_id(),
                        capability.finished_schema_fingerprint(),
                    )
                })
                .chain(tool_catalog.mutation_capabilities().map(|capability| {
                    (
                        capability.target_id(),
                        capability.finished_schema_fingerprint(),
                    )
                }))
                .chain(tool_catalog.subscription_capabilities().map(|capability| {
                    (
                        capability.target_id(),
                        capability.finished_schema_fingerprint(),
                    )
                }))
            {
                if targets.target(target_id).is_none() {
                    targets
                        .register(GraphqlExecutionTarget {
                            id: target_id.clone(),
                            class: GraphqlExecutionTargetClass::Local,
                            audience: None,
                            resource_type: None,
                            resource_id: None,
                            schema_fingerprint: schema_fingerprint.to_owned(),
                        })
                        .expect("custom capability target should register");
                }
            }
            let runtime = AiRuntime::builder()
                .principal_resolver(Arc::new(CountingResolver {
                    principal: principal.clone(),
                    resolutions: principal_resolutions.clone(),
                }))
                .access_policy(access_policy)
                .tool_authorization_policy(Arc::new(generated_authorization))
                .request_context_factory(Arc::new(ContextFactory))
                .graphql_executor(Arc::new(Executor {
                    refusal: refusal.clone(),
                    fail: fail_execution.clone(),
                    completed: completed_executions.clone(),
                }))
                .graphql_targets(targets)
                .egress_policy(egress_policy)
                .deployment_egress(AiDeploymentEgressBoundary {
                    allowed_destination_trust: [
                        AiDestinationTrust::Local,
                        AiDestinationTrust::ManagedProvider,
                    ]
                    .into_iter()
                    .collect(),
                    allowed_capabilities: [
                        AiEgressCapability::ModelInference,
                        AiEgressCapability::ToolResult,
                        AiEgressCapability::ImageAnalysis,
                        AiEgressCapability::ProviderFile,
                        AiEgressCapability::WebSearch,
                    ]
                    .into_iter()
                    .collect(),
                    maximum_classification: DataClassification::Internal,
                    maximum_bytes: 16_384,
                    maximum_attachments: 8,
                })
                .maximum_tool_maturity(if include_static_tools && !automatic_static {
                    ToolMaturity::SupervisedWrite
                } else {
                    ToolMaturity::AutonomousWrite
                })
                .generated_graphql_target_policy(generated_target_policy.clone())
                .tool_catalog(tool_catalog)
                .secret_store(Arc::new(EnvironmentSecretStore::new()))
                .content_protection_policy_resolver(Arc::new(ProtectionPolicy))
                .content_protector(Arc::new(DatabaseManagedContentProtector))
                .provider_with_compaction_admission(
                    provider,
                    "mock-profile",
                    compaction_admission.clone(),
                )
                .expect("mock provider should register")
                .build()
                .expect("test runtime should build");
            runtime
                .start_gate()
                .open(&crate::orm_runtime_recovery::open_test_epoch(&database).await)
                .expect("test runtime should open");

            Fixture {
                database,
                runtime: Arc::new(runtime),
                run_service,
                budget_service,
                audit,
                principal,
                mock,
                lease,
                scope,
                tool_policy_version,
                fail_execution,
                refusal,
                completed_executions,
                principal_resolutions,
                compaction_admission,
                generated_query_id,
                generated_query_fingerprint,
                generated_target_policy,
                automatic_mutation_id,
                automatic_mutation_fingerprint,
                mutation_catalog,
            }
        })
    }

    fn automatic_mutation_result(fixture: &Fixture) -> AiProviderCallResult {
        let automatic_mutation_id = fixture
            .automatic_mutation_id
            .as_ref()
            .expect("automatic fixture should expose its exact capability");
        let mut result = AiProviderCallResult::test_result(
            &fixture.lease,
            None,
            "automatic-mutation-response",
            vec![(
                "automatic-mutation-call",
                automatic_mutation_id.as_str(),
                json!({
                    "arguments": {"input": {"subject": "created by test"}},
                    "fields": {"recordId": true, "subject": true},
                    "relationships": {}
                }),
            )],
        );
        result.tool_calls[0].tool_fingerprint = fixture
            .automatic_mutation_fingerprint
            .clone()
            .expect("automatic fixture should expose its exact fingerprint");
        result
    }

    fn automatic_mutation_context(fixture: &Fixture) -> AiApplicationToolCallContext {
        AiApplicationToolCallContext::new(
            0,
            0,
            fixture.scope.clone(),
            "automatic-mutation-fault-test",
            "automatic-mutation-response",
        )
        .expect("automatic mutation context should validate")
    }

    fn automatic_mutation_route() -> AiToolResultEgressRoute {
        AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_automatic_mutation_result",
            "none",
            "egress-v1",
        )
        .expect("automatic mutation egress route should validate")
    }

    fn automatic_mutation_service(
        fixture: &Fixture,
        audit: Arc<dyn AiEgressDecisionAudit>,
    ) -> OrmAiApplicationToolCallService {
        OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            audit,
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("automatic mutation tool limits should validate"),
        )
    }

    async fn static_automatic_fixture() -> Fixture {
        fixture_with_optional_provider_and_automatic_static(
            MockProvider::new(Vec::new()),
            Arc::new(AllowAccess),
            true,
            None,
            true,
        )
        .await
    }

    fn static_automatic_result(fixture: &Fixture, record_id: &str) -> AiProviderCallResult {
        let id = AiToolId::parse("records.automatic").unwrap();
        let mut result = AiProviderCallResult::test_result(
            &fixture.lease,
            None,
            "static-mutation-response",
            vec![(
                "static-mutation-call",
                id.as_str(),
                json!({"recordId": record_id}),
            )],
        );
        result.tool_calls[0].tool_fingerprint = fixture
            .runtime
            .tool_catalog()
            .descriptor(&id)
            .unwrap()
            .fingerprint
            .clone();
        result
    }

    #[tokio::test]
    async fn classified_static_plan_is_explicit_and_keeps_read_only_defaults() {
        let fixture = static_automatic_fixture().await;
        let mut definitions = mixed_read_definitions(&fixture);
        let mut policy = static_read_policy(&fixture);
        let mut write_policy = AiToolPolicySet::new(ToolMaturity::AutonomousWrite);
        for id in ["records.read", "records.automatic", "records.update"] {
            let descriptor = fixture
                .runtime
                .tool_catalog()
                .descriptor(&AiToolId::parse(id).unwrap())
                .unwrap();
            write_policy.bind(AiToolPolicyBinding {
                tool_id: descriptor.id.clone(),
                fingerprint: descriptor.fingerprint.clone(),
                enabled: true,
            });
            if id != "records.read" {
                definitions.push(ModelToolDefinition {
                    tool_id: id.to_owned(),
                    provider_name: id.replace('.', "_"),
                    fingerprint: descriptor.fingerprint.clone(),
                    description: descriptor.description.clone(),
                    parameters: descriptor.argument_schema.clone(),
                    strict: true,
                    defer_loading: false,
                });
            }
        }
        let build = |definitions: Vec<ModelToolDefinition>, selected_policy: &AiToolPolicySet| {
            let mut base = plan(&fixture);
            base.request.tools = definitions;
            base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
            AiProviderCallPlan::new_with_classified_tools(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                base.correlation_id,
                fixture.runtime.tool_catalog(),
                selected_policy,
                &fixture.generated_target_policy,
            )
        };
        let admitted = build(definitions.clone(), &write_policy).unwrap();
        assert!(admitted.has_classified_application_tools());
        assert!(admitted.allows_native_control());
        assert!(!tool_plan(&fixture).allows_native_control());
        assert!(admitted.allows_native_control());
        assert!(admitted.clone().allows_native_control());
        assert!(!plan(&fixture).allows_native_control());
        let ordinary_read = read_capability_plan_with(
            &fixture,
            mixed_read_definitions(&fixture),
            &static_read_policy(&fixture),
            &fixture.generated_target_policy,
        )
        .unwrap();
        assert!(!ordinary_read.allows_native_control());
        assert!(!admitted.has_only_classified_mutations());
        assert_eq!(admitted.tool_rule_bindings.len(), 4);
        assert!(build(definitions.clone(), &policy).is_err());
        assert!(
            read_capability_plan_with(
                &fixture,
                definitions.clone(),
                &write_policy,
                &fixture.generated_target_policy
            )
            .is_err()
        );
        for change in 0..4 {
            let mut altered = definitions.clone();
            match change {
                0 => altered[2].fingerprint = "0".repeat(64),
                1 => altered[2].parameters = json!({"type":"object"}),
                2 => altered[2].tool_id = "unknown.tool".to_owned(),
                _ => altered[2].strict = false,
            }
            assert!(build(altered, &write_policy).is_err());
        }
        // Even a present entry remains disabled under an explicit policy snapshot.
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.automatic").unwrap())
            .unwrap();
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: false,
        });
        assert!(build(definitions, &policy).is_err());
    }

    #[tokio::test]
    async fn classified_static_escalated_approval_rechecks_exact_policy_before_effect() {
        let events = vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("escalated-response".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "escalated-call".to_owned(),
                tool_id: "records.automatic".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "escalated-call".to_owned(),
                arguments: json!({"recordId":"review"}),
            },
            ProviderEvent::Usage {
                input_tokens: 20,
                output_tokens: 8,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("escalated-response".to_owned()),
            },
        ];
        let fixture = fixture_with_optional_provider_and_automatic_static(
            MockProvider::new(events),
            Arc::new(AllowAccess),
            true,
            None,
            true,
        )
        .await;
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.automatic").unwrap())
            .unwrap();
        let mut policy = AiToolPolicySet::new(ToolMaturity::AutonomousWrite);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let mut base = plan(&fixture);
        base.request.tools = vec![ModelToolDefinition {
            tool_id: descriptor.id.as_str().to_owned(),
            provider_name: "records_automatic".to_owned(),
            fingerprint: descriptor.fingerprint.clone(),
            description: descriptor.description.clone(),
            parameters: descriptor.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        }];
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        let plan = AiProviderCallPlan::new_with_classified_tools(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            &policy,
            &fixture.generated_target_policy,
        )
        .unwrap();
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        );
        let result = executor.execute(&fixture.lease, plan).await.unwrap();
        let (service, approvals) = consequential_test_service(&fixture);
        // Native ephemeral providers cannot leave a human wait with a running lease.
        assert!(
            service
                .prepare_native_approval(
                    &fixture.lease,
                    &result,
                    automatic_mutation_context(&fixture)
                )
                .await
                .is_err()
        );
        let requested = service
            .request_approval(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                OffsetDateTime::now_utc() + Duration::minutes(5),
                false,
            )
            .await
            .unwrap();
        let row = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .unwrap()
            .unwrap();
        approvals
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: row.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: row.row_version,
                },
            )
            .await
            .unwrap();
        fixture.tool_policy_version.store(2, Ordering::SeqCst);
        assert!(
            service
                .execute_approved(
                    requested.lease(),
                    requested.approval_id(),
                    requested.tool_call_id(),
                    automatic_mutation_route()
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        fixture.tool_policy_version.store(1, Ordering::SeqCst);
        let outcome = service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                automatic_mutation_route(),
            )
            .await
            .unwrap();
        assert!(outcome.persisted().is_some());
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        assert!(
            service
                .execute_approved(
                    requested.lease(),
                    requested.approval_id(),
                    requested.tool_call_id(),
                    automatic_mutation_route()
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn direct_approval_required_generated_mutation_executes_once_after_approval() {
        let fixture = fixture_with_optional_provider_and_automatic_static_with_start(
            MockProvider::new(Vec::new()),
            Arc::new(AllowAccess),
            Some(AiMutationExecutionPolicy::ApprovalRequired),
            None,
            false,
            true,
        )
        .await;
        let result =
            commit_broker_provider_budget(&fixture, automatic_mutation_result(&fixture)).await;
        let (service, approvals) = consequential_test_service(&fixture);
        let requested = service
            .request_approval(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                OffsetDateTime::now_utc() + Duration::minutes(5),
                false,
            )
            .await
            .expect("direct approval request");
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .unwrap()
            .unwrap();
        approvals
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: approval.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: approval.row_version,
                },
            )
            .await
            .expect("approve");
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        let outcome = service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                automatic_mutation_route(),
            )
            .await
            .expect("approved execution");
        assert!(
            outcome
                .persisted()
                .is_some_and(|call| call.state() == AiApplicationToolCallState::Completed),
            "approved generated mutation did not complete: {outcome:?}"
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        assert!(
            service
                .execute_approved(
                    requested.lease(),
                    requested.approval_id(),
                    requested.tool_call_id(),
                    automatic_mutation_route(),
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refused_transient_manifest_never_creates_a_run_tool_call_record() {
        // A previously compiled profile treats the update argument as a
        // normal tool input. The current owning SDL declares it transient.
        let marked_sdl = STATIC_TOOL_SDL.replace(
            "updateRecord(id: ID!)",
            "updateRecord(id: ID! @transientInput)",
        );
        let rule = crate::AiDisclosureRule::exportable(DataClassification::Internal);
        let disclosure = AiDisclosureSchema::new(
            "record-update-v1",
            AiDisclosureShape::object(
                rule,
                [(
                    "updateRecord".to_owned(),
                    AiDisclosureShape::object(
                        rule,
                        [("recordId".to_owned(), AiDisclosureShape::scalar(rule))],
                    ),
                )],
            ),
        )
        .unwrap();
        let profile = crate::AiGraphqlToolProfile::automatic_mutation(
            "reviewed-update",
            "updateRecord",
            "Update one reviewed record",
            vec![crate::AiGraphqlSelection::scalar("recordId")],
            disclosure,
            4_096,
            1,
            AiToolRisk::NonIdempotentWrite,
            false,
        )
        .unwrap()
        .with_inputs([crate::AiGraphqlProfileInput::string(
            "RecordId",
            "Record identifier",
            true,
            1,
            64,
        )])
        .with_arguments([crate::AiGraphqlArgumentPlan::new(
            "id",
            crate::AiGraphqlArgumentValue::input("RecordId"),
        )]);
        let mut builder = crate::AiGraphqlToolManifestBuilder::new(
            "records",
            GraphqlExecutionTargetId::parse("local-application").unwrap(),
            STATIC_TOOL_SDL,
        )
        .unwrap();
        builder.add_custom_profile(profile).unwrap();
        let mut manifest = builder.build().unwrap();
        manifest.finished_schema_fingerprint = crate::finished_schema_fingerprint(&marked_sdl);
        let entry = &mut manifest.entries[0];
        let mut contract = entry.descriptor.graphql_contract.clone().unwrap();
        contract.schema_fingerprint = manifest.finished_schema_fingerprint.clone();
        entry.descriptor = entry.descriptor.clone().with_graphql_contract(contract);
        let id = entry.descriptor.id.clone();
        let fingerprint = entry.descriptor.fingerprint.clone();
        manifest.fingerprint = crate::canonical_json_hash(&json!({
            "format": "graphql-orm-ai-graphql-tool-manifest-v1",
            "version": manifest.version,
            "subgraph_id": manifest.subgraph_id,
            "finished_schema_fingerprint": manifest.finished_schema_fingerprint,
            "entries": manifest.entries,
        }));

        let mut tools = AiToolCatalog::new();
        assert!(matches!(
            manifest.register_into(
                &marked_sdl,
                &mut tools,
                &GraphqlOperationCatalog::compose(std::iter::empty()),
                &crate::DenyAllAiGeneratedGraphqlOperationPolicy,
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "GraphQL tool document maps a transient argument at Mutation.updateRecord"
        ));
        let fixture = fixture_with_tools_and_egress(
            MockProvider::new(Vec::new()),
            Arc::new(AllowAccess),
            None,
            None,
            false,
            true,
            Some((tools, Arc::new(AllowEgress))),
        )
        .await;
        let mut result = AiProviderCallResult::test_result(
            &fixture.lease,
            None,
            "transient-response",
            vec![(
                "transient-call",
                id.as_str(),
                json!({"RecordId": "request-only-value"}),
            )],
        );
        result.tool_calls[0].tool_fingerprint = fingerprint;
        let service = automatic_mutation_service(&fixture, fixture.audit.clone());
        let outcome = service
            .execute_automatic_mutation(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                automatic_mutation_route(),
            )
            .await;
        assert!(matches!(outcome, Err(AiError::Forbidden)), "{outcome:?}");
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        assert!(
            AiToolCallRecord::query(fixture.database.pool())
                .limit(10)
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn classified_static_automatic_lifecycle_retains_trusted_origin_and_does_not_replay() {
        let fixture = static_automatic_fixture().await;
        let result = static_automatic_result(&fixture, "54");
        let service = automatic_mutation_service(&fixture, fixture.audit.clone());
        assert_eq!(
            service
                .classify_tool_call(
                    &fixture.lease,
                    &result,
                    &automatic_mutation_context(&fixture)
                )
                .await
                .unwrap(),
            crate::AiApplicationToolDisposition::AutomaticMutation
        );
        let outcome = service
            .execute_automatic_mutation(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                automatic_mutation_route(),
            )
            .await
            .unwrap();
        assert!(outcome.persisted().is_some());
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        let call = AiToolCallRecord::find_by_id(&fixture.database, &outcome.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        let origin: crate::AiToolExecutionProvenance =
            serde_json::from_value(call.execution_provenance.unwrap()).unwrap();
        assert_eq!(origin.session_id(), fixture.lease.session_id());
        assert_eq!(origin.run_id(), fixture.lease.run_id());
        assert_eq!(origin.provider_call_id(), "static-mutation-call");
        assert_eq!(origin.argument_hash(), call.argument_hash);
        assert!(origin.approval_id().is_none());
        assert!(!serde_json::to_string(&origin).unwrap().contains("recordId"));
        assert!(
            service
                .execute_automatic_mutation(
                    &fixture.lease,
                    &result,
                    automatic_mutation_context(&fixture),
                    automatic_mutation_route()
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn classified_static_policy_escalation_refuses_automatic_effect_before_checkpoint() {
        let fixture = static_automatic_fixture().await;
        let result = static_automatic_result(&fixture, "review");
        let service = automatic_mutation_service(&fixture, fixture.audit.clone());
        assert_eq!(
            service
                .classify_tool_call(
                    &fixture.lease,
                    &result,
                    &automatic_mutation_context(&fixture)
                )
                .await
                .unwrap(),
            crate::AiApplicationToolDisposition::ApprovalRequired
        );
        assert!(
            service
                .execute_automatic_mutation(
                    &fixture.lease,
                    &result,
                    automatic_mutation_context(&fixture),
                    automatic_mutation_route()
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        assert!(
            AiToolCallRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
        let mut changed = result.clone();
        changed.tool_calls[0].arguments = json!({"recordId": "54", "unregistered": true});
        assert!(
            service
                .classify_tool_call(
                    &fixture.lease,
                    &changed,
                    &automatic_mutation_context(&fixture)
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn automatic_mutation_post_effect_faults_converge_without_replay() {
        for fault in [
            AutomaticMutationTestFault::AfterResolver,
            AutomaticMutationTestFault::SerializeResult,
            AutomaticMutationTestFault::BoundResult,
            AutomaticMutationTestFault::ReauthorizeResult,
            AutomaticMutationTestFault::ProtectResult,
            AutomaticMutationTestFault::FinishResult,
        ] {
            let fixture = automatic_mutation_fixture().await;
            let result = automatic_mutation_result(&fixture);
            let service = automatic_mutation_service(&fixture, fixture.audit.clone())
                .with_automatic_mutation_fault(fault);
            let outcome = service
                .execute_automatic_mutation(
                    &fixture.lease,
                    &result,
                    automatic_mutation_context(&fixture),
                    automatic_mutation_route(),
                )
                .await
                .expect("post-effect failure should durably converge");
            assert!(matches!(
                outcome,
                AiConsequentialToolCallOutcome::RecoveryRequired { .. }
            ));
            assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
            let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
                .await
                .expect("run lookup should succeed")
                .expect("run should remain auditable");
            assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
            assert_eq!(
                run.error_code.as_deref(),
                Some("automatic_mutation_uncertain")
            );
            let calls = AiToolCallRecord::query(fixture.database.pool())
                .filter(AiToolCallRecordWhereInput {
                    run_id: Some(UuidFilter {
                        eq: Some(fixture.lease.run_id().0),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .limit(2)
                .fetch_all()
                .await
                .expect("automatic call checkpoint should be queryable");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].state, "executing");
            assert!(
                service
                    .execute_automatic_mutation(
                        &fixture.lease,
                        &result,
                        automatic_mutation_context(&fixture),
                        automatic_mutation_route(),
                    )
                    .await
                    .is_err(),
                "terminal recovery must fence replay"
            );
            assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn automatic_mutation_egress_audit_failure_is_exactly_persisted() {
        let fixture = automatic_mutation_fixture().await;
        let result = automatic_mutation_result(&fixture);
        let service = automatic_mutation_service(&fixture, Arc::new(FailAudit));
        let outcome = service
            .execute_automatic_mutation(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                automatic_mutation_route(),
            )
            .await
            .expect("known resolver success and audit failure should persist");
        let persisted = outcome
            .persisted()
            .expect("audit failure is a known durable result");
        assert_eq!(
            persisted.state(),
            AiApplicationToolCallState::EgressAuditFailed
        );
        assert!(persisted.model_input().is_none());
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        let call = AiToolCallRecord::find_by_id(&fixture.database, &persisted.id().0)
            .await
            .expect("tool call lookup should succeed")
            .expect("tool call should remain auditable");
        assert_eq!(call.state, "egress_audit_failed");
        assert!(call.protected_result.is_some());
        assert!(call.completed_at.is_some());
    }

    #[tokio::test]
    async fn one_custom_tool_definition_still_requires_parallel_rule_capability() {
        let fixture = fixture(Vec::new()).await;
        let plan = tool_plan(&fixture);
        assert_eq!(plan.request.tools.len(), 1);

        let mut constraints = test_rules(fixture.scope.clone()).constraints().clone();
        constraints.allowed_provider_capabilities = Some(BTreeSet::from([
            AiRuleProviderCapability::Streaming,
            AiRuleProviderCapability::CustomTools,
        ]));
        let without_parallel = AiAgentRuleResolution::new(
            AiResolvedRuleSet::new(fixture.scope.clone(), constraints.clone(), Vec::new())
                .expect("test rules should validate"),
            OffsetDateTime::now_utc(),
        )
        .expect("test rule resolution should validate");
        assert!(matches!(
            plan.project_rule_usage(&without_parallel, AiRuleRunUsage::default(), false),
            Err(AiError::EgressDenied)
        ));

        constraints
            .allowed_provider_capabilities
            .as_mut()
            .expect("test allowlist should exist")
            .insert(AiRuleProviderCapability::ParallelToolCalls);
        let with_parallel = AiAgentRuleResolution::new(
            AiResolvedRuleSet::new(fixture.scope, constraints, Vec::new())
                .expect("test rules should validate"),
            OffsetDateTime::now_utc(),
        )
        .expect("test rule resolution should validate");
        plan.project_rule_usage(&with_parallel, AiRuleRunUsage::default(), false)
            .expect("both custom-tool capabilities should permit the estimate");
    }

    #[tokio::test]
    async fn retained_dynamic_tools_and_governed_web_search_share_one_plan() {
        let fixture = fixture(Vec::new()).await;
        let plan = dynamic_web_search_plan(&fixture, 2);
        let resolution = AiAgentRuleResolution::new(
            test_rules(fixture.scope.clone()),
            OffsetDateTime::now_utc(),
        )
        .expect("test rules should resolve");
        plan.project_rule_usage(&resolution, AiRuleRunUsage::default(), false)
            .expect("the combined tool and hosted-search estimate should fit current rules");

        crate::AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
            plan,
            crate::AiToolResultEgressRoute::new(
                "mock-profile",
                "local-mock",
                AiDestinationTrust::ManagedProvider,
                "test_inference",
                "none",
                "egress-v1",
            )
            .expect("test result-egress route should validate"),
            resolution.rules().clone(),
            false,
        )
        .expect("governed hosted search should coexist with retained dynamic tools");
    }

    #[tokio::test]
    async fn compaction_readmits_the_model_and_rejects_a_replacement_adapter_before_dispatch() {
        for (profile, admitted, dispatched) in [
            ("mock-profile", false, false),
            ("retired-profile", true, false),
            ("mock-profile", true, true),
        ] {
            check_compaction_dispatch(profile, admitted, false, false, dispatched).await;
        }
    }

    #[tokio::test]
    async fn compaction_refuses_a_same_profile_replacement_adapter() {
        check_compaction_dispatch("mock-profile", true, true, false, false).await;
    }

    #[tokio::test]
    async fn compaction_refuses_a_lease_that_expires_during_host_admission() {
        check_compaction_dispatch("mock-profile", true, false, true, false).await;
    }

    async fn check_compaction_dispatch(
        profile: &str,
        admitted: bool,
        replaces_adapter: bool,
        expires_during_admission: bool,
        dispatched: bool,
    ) {
        use crate::{AiProvider as _, ModelReasoningEffort, ModelReasoningEffortProfile};
        let mock = MockProvider::new(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("summary".into()),
            },
            ProviderEvent::TextDelta {
                text: "summary".into(),
            },
            ProviderEvent::Usage {
                input_tokens: 10,
                output_tokens: 3,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("summary".into()),
            },
        ]);
        let capabilities = mock.capabilities();
        let mock = mock.with_capabilities(crate::ProviderCapabilities {
            reasoning_effort_profiles: vec![
                ModelReasoningEffortProfile::new(
                    "mock-model",
                    [ModelReasoningEffort::Low],
                    ModelReasoningEffort::Low,
                )
                .unwrap(),
            ],
            ..capabilities
        });
        let fixture = fixture_with_provider(mock).await;
        let mut plan = plan(&fixture);
        plan.request.reasoning_effort = ModelReasoningEffort::Low;
        plan.budget.reasoning_effort = ModelReasoningEffort::Low;
        plan.transfers[0].provider_profile_id = profile.to_owned();
        plan.transfers[0].purpose = crate::provider::CONTEXT_COMPACTION_PURPOSE.to_owned();
        let selection = crate::AiSessionExecutionSelection::new(
            plan.provider_kind.clone(),
            profile,
            plan.request.model.as_str(),
            ModelReasoningEffort::Low,
        )
        .unwrap();
        let encoded = selection.encode().unwrap();
        AiSessionRecord::update_by_id(
            &fixture.database,
            &fixture.lease.session_id().0,
            crate::persistence::UpdateAiSessionRecordInput {
                execution_selection: Some(Some(encoded.clone())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        AiRunRecord::update_by_id(
            &fixture.database,
            &fixture.lease.run_id().0,
            crate::persistence::UpdateAiRunRecordInput {
                execution_selection: Some(Some(encoded)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        let lease = crate::orm_runs::lease_from_record(&run).unwrap();
        let plan = AiProviderCallPlan::new(
            plan.provider_kind,
            plan.request,
            plan.budget,
            plan.transfers,
            plan.correlation_id,
        )
        .expect("pinned compaction plan should validate");
        // Change host admission after constructing the request and before dispatch.
        fixture
            .compaction_admission
            .admitted
            .store(admitted, Ordering::SeqCst);
        if replaces_adapter {
            // Both routes have the same kind, profile, and model. The
            // registered adapter is a different instance from the approved one.
            *fixture.compaction_admission.provider.lock().unwrap() =
                Arc::new(MockProvider::new(vec![]).with_capabilities(fixture.mock.capabilities()));
        }
        let clock = FixedClock::new(OffsetDateTime::now_utc());
        if expires_during_admission {
            *fixture
                .compaction_admission
                .expire_during_admission
                .lock()
                .unwrap() = Some(clock.clone());
        }
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(clock.clone()),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        )
        .with_context_compaction_selection_reader(Arc::new(CompactionSelectionReader {
            selection,
            durable: crate::OrmAiRunExecutionSelectionReader::new(
                fixture.database.clone(),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(AllowAccess),
                Arc::new(clock),
            ),
        }));
        let result = executor.execute(&lease, plan).await;
        if dispatched {
            result.expect("the admitted profile and model should dispatch");
        } else {
            assert!(matches!(result, Err(AiError::PreTransportProviderFailed)));
        }
        assert_eq!(fixture.mock.request_count(), u64::from(dispatched));
    }

    fn plan(fixture: &Fixture) -> AiProviderCallPlan {
        let request = ModelRequest {
            model: "mock-model".to_owned(),
            instructions: vec!["Return a bounded test response".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::ProviderRetained,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        };
        let budget = AiBudgetReservationRequest {
            scope: fixture.scope.clone(),
            session_id: fixture.lease.session_id(),
            run_id: fixture.lease.run_id(),
            attempt_id: fixture.lease.attempt_id(),
            lease_generation: fixture.lease.lease_generation(),
            provider_kind: ProviderKind::OpenAiCompatible,
            model: request.model.clone(),
            reasoning_effort: request.reasoning_effort,
            pricing_policy_version: "test-pricing-v1".to_owned(),
            estimate: AiBudgetAmounts {
                input_tokens: 100,
                output_tokens: 100,
                tool_units: 0,
                image_units: 0,
                cost_microunits: 100,
                runs: 1,
            },
            idempotency_key: format!("provider:{}:1", fixture.lease.attempt_id()),
            expires_at: OffsetDateTime::now_utc() + Duration::minutes(2),
        };
        let estimated_bytes = request.conservative_egress_bytes();
        let manifest = AiEgressManifest {
            provider_profile_id: "mock-profile".to_owned(),
            provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
            model: request.model.clone(),
            destination: "local-mock".to_owned(),
            destination_trust: AiDestinationTrust::ManagedProvider,
            capability: AiEgressCapability::ModelInference,
            scope: fixture.scope.clone(),
            session_id: Some(fixture.lease.session_id()),
            run_id: Some(fixture.lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "message_block".to_owned(),
                reference: "test-source".to_owned(),
                classification: DataClassification::Internal,
                trust: AiSourceTrust::UserProvided,
            }],
            estimated_bytes,
            estimated_tokens: 100,
            attachment_count: 0,
            purpose: "test_inference".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "egress-v1".to_owned(),
            consent_reference: None,
        };
        AiProviderCallPlan::new(
            ProviderKind::OpenAiCompatible,
            request,
            budget,
            vec![manifest],
            "provider-call-test",
        )
        .expect("test provider plan should validate")
    }

    #[cfg(feature = "provider-openai-core")]
    fn background_plan(fixture: &Fixture) -> AiProviderCallPlan {
        let request = ModelRequest {
            model: "mock-model".to_owned(),
            instructions: vec!["Return a bounded background test response".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "hello in the background".to_owned(),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        };
        let budget = AiBudgetReservationRequest {
            scope: fixture.scope.clone(),
            session_id: fixture.lease.session_id(),
            run_id: fixture.lease.run_id(),
            attempt_id: fixture.lease.attempt_id(),
            lease_generation: fixture.lease.lease_generation(),
            provider_kind: ProviderKind::OpenAi,
            model: request.model.clone(),
            reasoning_effort: request.reasoning_effort,
            pricing_policy_version: "test-pricing-v1".to_owned(),
            estimate: AiBudgetAmounts {
                input_tokens: 100,
                output_tokens: 100,
                tool_units: 0,
                image_units: 0,
                cost_microunits: 100,
                runs: 1,
            },
            idempotency_key: format!("provider-background:{}:1", fixture.lease.attempt_id()),
            expires_at: OffsetDateTime::now_utc() + Duration::minutes(2),
        };
        let manifest = AiEgressManifest {
            provider_profile_id: "mock-profile".to_owned(),
            provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
            model: request.model.clone(),
            destination: "local-mock".to_owned(),
            destination_trust: AiDestinationTrust::Local,
            capability: AiEgressCapability::ModelInference,
            scope: fixture.scope.clone(),
            session_id: Some(fixture.lease.session_id()),
            run_id: Some(fixture.lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "message_block".to_owned(),
                reference: "background-test-source".to_owned(),
                classification: DataClassification::Internal,
                trust: AiSourceTrust::UserProvided,
            }],
            estimated_bytes: request.conservative_egress_bytes(),
            estimated_tokens: 100,
            attachment_count: 0,
            purpose: "test_background_inference".to_owned(),
            retention: AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
            residency: None,
            policy_version: "egress-v1".to_owned(),
            consent_reference: None,
        };
        AiProviderCallPlan::new(
            ProviderKind::OpenAi,
            request,
            budget,
            vec![manifest],
            "provider-background-test",
        )
        .expect("background provider plan should validate")
    }

    #[cfg(feature = "provider-openai-core")]
    struct BackgroundReconciliationFixture {
        fixture: Fixture,
        accepted: AiOpenAiBackgroundSubmission,
        clock: FixedClock,
        service: OrmAiOpenAiBackgroundReconciliationService,
    }

    #[cfg(feature = "provider-openai-core")]
    async fn background_reconciliation_fixture(
        windows: AiOpenAiBackgroundReconciliationWindows,
        limits: AiOpenAiBackgroundReconciliationLimits,
    ) -> BackgroundReconciliationFixture {
        background_reconciliation_fixture_with_access(windows, limits, Arc::new(AllowAccess)).await
    }

    #[cfg(feature = "provider-openai-core")]
    async fn background_reconciliation_fixture_with_access(
        windows: AiOpenAiBackgroundReconciliationWindows,
        limits: AiOpenAiBackgroundReconciliationLimits,
        access_policy: Arc<dyn AiAccessPolicy>,
    ) -> BackgroundReconciliationFixture {
        background_reconciliation_fixture_with_observation(
            windows,
            limits,
            access_policy,
            ProviderBackgroundObservation::new(ProviderBackgroundStatus::Queued, Vec::new(), None)
                .expect("queued observation should validate"),
        )
        .await
    }

    #[cfg(feature = "provider-openai-core")]
    async fn background_reconciliation_fixture_with_observation(
        windows: AiOpenAiBackgroundReconciliationWindows,
        limits: AiOpenAiBackgroundReconciliationLimits,
        access_policy: Arc<dyn AiAccessPolicy>,
        observation: ProviderBackgroundObservation,
    ) -> BackgroundReconciliationFixture {
        let provider_created_at = OffsetDateTime::now_utc().unix_timestamp();
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                streaming: true,
                structured_output: true,
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission(
                "resp_background_reconciliation_1",
                "queued",
                provider_created_at,
            )
            .with_background_observation(observation);
        background_reconciliation_fixture_with_mock(windows, limits, access_policy, mock).await
    }

    #[cfg(feature = "provider-openai-core")]
    async fn background_reconciliation_fixture_with_retrieval_failure(
        windows: AiOpenAiBackgroundReconciliationWindows,
        limits: AiOpenAiBackgroundReconciliationLimits,
        failure: MockBackgroundRetrievalFailure,
    ) -> BackgroundReconciliationFixture {
        let provider_created_at = OffsetDateTime::now_utc().unix_timestamp();
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                streaming: true,
                structured_output: true,
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission(
                "resp_background_reconciliation_1",
                "queued",
                provider_created_at,
            )
            .with_background_retrieval_failure(failure);
        background_reconciliation_fixture_with_mock(windows, limits, Arc::new(AllowAccess), mock)
            .await
    }

    #[cfg(feature = "provider-openai-core")]
    async fn background_reconciliation_fixture_with_mock(
        windows: AiOpenAiBackgroundReconciliationWindows,
        limits: AiOpenAiBackgroundReconciliationLimits,
        access_policy: Arc<dyn AiAccessPolicy>,
        mock: MockProvider,
    ) -> BackgroundReconciliationFixture {
        let fixture = fixture_with_provider_and_access(mock, access_policy).await;
        let submission_service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        )
        .with_reconciliation_windows(windows);
        let accepted = submission_service
            .submit(&fixture.lease, background_plan(&fixture))
            .await
            .expect("background submission should be accepted");
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &fixture.database,
            &accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("accepted submission should exist");
        let now = OffsetDateTime::from_unix_timestamp(
            submission
                .submitted_at
                .expect("accepted submission should record local time"),
        )
        .expect("accepted submission time should be valid");
        let clock = FixedClock::new(now);
        let service = OrmAiOpenAiBackgroundReconciliationService::new(
            fixture.database.clone(),
            Arc::new(clock.clone()),
            limits,
        )
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
        BackgroundReconciliationFixture {
            fixture,
            accepted,
            clock,
            service,
        }
    }

    #[cfg(feature = "provider-openai-core")]
    async fn insert_background_receipt(
        test: &BackgroundReconciliationFixture,
        provider_profile_id: &str,
        provider_event_id: &str,
        provider_event_kind: &str,
        provider_response_id: &str,
    ) -> AiProviderWebhookReceiptRecordKey {
        let (receipt_key, id) =
            crate::providers::webhook_receipt_identity(provider_profile_id, provider_event_id);
        let key = AiProviderWebhookReceiptRecordKey {
            id,
            provider_kind: "openai".to_owned(),
        };
        let create_key = key.clone();
        let provider_profile_id = provider_profile_id.to_owned();
        let provider_event_id = provider_event_id.to_owned();
        let provider_event_kind = provider_event_kind.to_owned();
        let provider_response_id = provider_response_id.to_owned();
        let now = test.clock.now().unix_timestamp();
        // Intake writes receipts through the worker grant; the service's
        // public handle deliberately does not carry it.
        crate::orm_webhooks::with_provider_webhook_receipt_policy(
            test.service.database().clone(),
            crate::AiTrustedWorkerEntityFallback::Deny,
        )
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.insert::<AiProviderWebhookReceiptRecord>(
                    CreateAiProviderWebhookReceiptRecordInput {
                        id: create_key.id,
                        receipt_key,
                        provider_kind: create_key.provider_kind,
                        provider_profile_id,
                        provider_event_id,
                        provider_event_kind,
                        provider_created_at: now,
                        provider_response_id: Some(provider_response_id),
                        run_id: None,
                        attempt_id: None,
                        signature_verified: true,
                        state: "pending_reconciliation".to_owned(),
                        safe_error_code: None,
                        received_at: now,
                        processed_at: None,
                    },
                )
                .await
                .map(|_| ())
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("verified background receipt should insert");
        key
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_submission_binds_one_call_and_parks_run_without_a_lease() {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                streaming: true,
                structured_output: true,
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission("resp_background_orm_1", "queued", now);
        let fixture = fixture_with_provider(mock).await;
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        );

        let accepted = service
            .submit(&fixture.lease, background_plan(&fixture))
            .await
            .expect("exact background submission should be accepted");
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(accepted.run_id(), fixture.lease.run_id());
        assert_eq!(accepted.attempt_id(), fixture.lease.attempt_id());
        assert_eq!(
            accepted.lease_generation(),
            fixture.lease.lease_generation()
        );
        assert_eq!(accepted.provider_profile_id(), "mock-profile");
        assert_eq!(accepted.maximum_output_tokens(), 100);
        assert!(!accepted.provider_store());
        assert_eq!(accepted.provider_response_id(), "resp_background_orm_1");
        assert_eq!(accepted.provider_status(), "queued");

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &fixture.database,
            &accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.run_id, fixture.lease.run_id().0);
        assert_eq!(submission.attempt_id, fixture.lease.attempt_id());
        assert_eq!(
            submission.lease_generation,
            fixture.lease.lease_generation()
        );
        assert_eq!(submission.provider_kind, "openai");
        assert_eq!(submission.provider_profile_id, "mock-profile");
        assert_eq!(submission.provider_model, "mock-model");
        assert_eq!(submission.maximum_output_tokens, 100);
        assert_eq!(submission.provider_store, Some(false));
        assert_eq!(submission.state, "waiting_provider");
        assert_eq!(
            submission.provider_response_id.as_deref(),
            Some("resp_background_orm_1")
        );
        assert_eq!(submission.provider_status.as_deref(), Some("queued"));
        assert_eq!(submission.provider_created_at, Some(now));
        assert!(submission.submitted_at.is_some());
        assert!(submission.reconciliation_owner.is_none());
        assert_eq!(submission.reconciliation_generation, 0);
        assert!(submission.reconciliation_lease_expires_at.is_none());
        assert_eq!(
            submission.reconciliation_next_attempt_at,
            submission.submitted_at
        );
        assert_eq!(submission.reconciliation_retry_count, 0);
        assert!(
            submission
                .reconciliation_deadline
                .is_some_and(|deadline| deadline > submission.submitted_at.unwrap_or(i64::MAX))
        );
        assert!(submission.reconciled_at.is_none());
        assert!(submission.retrieval_egress_decision_id.is_none());
        assert!(submission.terminal_message_id.is_none());
        assert_eq!(submission.row_version, 1);

        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::WaitingProvider.as_str());
        assert_eq!(run.attempt_id, Some(fixture.lease.attempt_id()));
        assert_eq!(run.lease_generation, fixture.lease.lease_generation());
        assert!(run.lease_owner.is_none());
        assert!(run.lease_expires_at.is_none());
        assert!(run.lease_heartbeat_at.is_none());

        let reservation = AiBudgetReservationRecord::find_by_id(
            &fixture.database,
            &accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(reservation.state, "uncertain");
        assert!(reservation.reconciled_at.is_some());
        assert!(reservation.actual_input_tokens.is_none());
        assert!(reservation.actual_output_tokens.is_none());

        let audit_actions = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiAuditEventRecord>()
                        .fetch_all()
                        .await
                        .map(|rows| {
                            rows.into_iter()
                                .filter(|row| {
                                    row.resource_kind == "ai_provider_background_submission"
                                })
                                .map(|row| row.action)
                                .collect::<Vec<_>>()
                        })
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("background audit events should query");
        assert_eq!(audit_actions.len(), 2);
        assert!(
            audit_actions
                .iter()
                .any(|action| action == "prepare_provider_background_submission")
        );
        assert!(
            audit_actions
                .iter()
                .any(|action| action == "accept_provider_background_submission")
        );

        let debug = format!("{accepted:?}");
        assert!(!debug.contains("resp_background_orm_1"));
        assert!(!debug.contains("mock-profile"));
        assert!(!debug.contains(&fixture.lease.run_id().0.to_string()));

        assert!(
            service
                .submit(&fixture.lease, background_plan(&fixture))
                .await
                .is_err()
        );
        assert_eq!(fixture.mock.request_count(), 1);
    }

    #[cfg(feature = "provider-openai-core")]
    #[test]
    fn background_reconciliation_worker_limits_are_strictly_bounded() {
        assert_eq!(
            AiOpenAiBackgroundReconciliationLimits::default(),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::minutes(5),
                64,
                16,
                8,
            )
            .expect("default worker limits should validate")
        );
        assert!(
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(5),
                Duration::hours(1),
                256,
                100,
                16,
            )
            .is_ok()
        );
        for invalid in [
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::ZERO,
                Duration::minutes(1),
                1,
                1,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(5) + Duration::SECOND,
                Duration::minutes(1),
                1,
                1,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::ZERO,
                1,
                1,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::hours(1) + Duration::SECOND,
                1,
                1,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::minutes(1),
                0,
                1,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::minutes(1),
                257,
                1,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::minutes(1),
                1,
                101,
                1,
            ),
            AiOpenAiBackgroundReconciliationLimits::new(
                Duration::minutes(1),
                Duration::minutes(1),
                1,
                1,
                17,
            ),
        ] {
            assert!(matches!(invalid, Err(AiError::InvalidConfiguration(_))));
        }
    }

    #[cfg(feature = "provider-openai-core")]
    #[test]
    fn background_retrieval_route_and_limits_are_strictly_bounded() {
        assert_eq!(
            AiOpenAiBackgroundRetrievalLimits::default(),
            AiOpenAiBackgroundRetrievalLimits::new(
                64 * 1024 * 1024,
                64 * 1024 * 1024,
                4_096,
                4_096,
                Duration::seconds(30),
                Duration::minutes(5),
            )
            .expect("default retrieval limits should validate")
        );
        for invalid in [
            AiOpenAiBackgroundRetrievalLimits::new(0, 1, 1, 1, Duration::SECOND, Duration::SECOND),
            AiOpenAiBackgroundRetrievalLimits::new(1, 2, 1, 1, Duration::SECOND, Duration::SECOND),
            AiOpenAiBackgroundRetrievalLimits::new(1, 1, 0, 1, Duration::SECOND, Duration::SECOND),
            AiOpenAiBackgroundRetrievalLimits::new(
                1,
                1,
                1,
                4_097,
                Duration::SECOND,
                Duration::SECOND,
            ),
            AiOpenAiBackgroundRetrievalLimits::new(1, 1, 1, 1, Duration::ZERO, Duration::SECOND),
            AiOpenAiBackgroundRetrievalLimits::new(
                1,
                1,
                1,
                1,
                Duration::SECOND,
                Duration::hours(1) + Duration::SECOND,
            ),
        ] {
            assert!(matches!(invalid, Err(AiError::InvalidConfiguration(_))));
        }
        assert!(
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .is_ok()
        );
        assert!(matches!(
            AiOpenAiBackgroundRetrievalRoute::new("", "local-mock", "retrieval-v1"),
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn concurrent_reconcilers_receive_one_exact_fenced_claim() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let (first, second) = tokio::join!(
            test.service.claim_next("reconciler-a"),
            test.service.claim_next("reconciler-b"),
        );
        let first = first.expect("first claim attempt should not fail");
        let second = second.expect("second claim attempt should not fail");
        let claims = [first, second].into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(claims.len(), 1, "only one reconciliation fence may win");
        let claim = &claims[0];
        assert_eq!(claim.submission_id(), test.accepted.submission_id());
        assert_eq!(claim.run_id(), test.fixture.lease.run_id());
        assert_eq!(claim.attempt_id(), test.fixture.lease.attempt_id());
        assert_eq!(
            claim.original_lease_generation(),
            test.fixture.lease.lease_generation()
        );
        assert_eq!(claim.reconciliation_generation(), 1);
        assert_eq!(claim.retry_count(), 0);

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "reconciling");
        assert_eq!(
            submission.reconciliation_owner.as_deref(),
            Some(claim.worker_id())
        );
        assert_eq!(submission.reconciliation_generation, 1);
        assert_eq!(
            submission.reconciliation_lease_expires_at,
            Some(claim.reconciliation_lease_expires_at().unix_timestamp())
        );
        assert_eq!(
            submission.reconciliation_next_attempt_at,
            submission.reconciliation_lease_expires_at
        );

        let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::WaitingProvider.as_str());
        assert_eq!(run.attempt_id, Some(test.fixture.lease.attempt_id()));
        assert!(run.lease_owner.is_none());

        let debug = format!("{claim:?}");
        assert!(!debug.contains("resp_background_reconciliation_1"));
        assert!(!debug.contains("mock-profile"));
        assert!(!debug.contains(&test.fixture.lease.run_id().0.to_string()));
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn reconciliation_claim_matches_only_the_exact_verified_receipt() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let wrong_profile = insert_background_receipt(
            &test,
            "other-profile",
            "evt_wrong_profile",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        let wrong_response = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_wrong_response",
            "response_completed",
            "resp_other_background",
        )
        .await;
        let exact = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_exact_background",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;

        let claim = test
            .service
            .claim_next("reconciler-receipt")
            .await
            .expect("receipt-backed claim should not fail")
            .expect("accepted submission should be eligible");
        let exact_receipt =
            AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &exact)
                .await
                .expect("exact receipt should query")
                .expect("exact receipt should exist");
        assert_eq!(exact_receipt.state, "matched_pending");
        assert_eq!(exact_receipt.run_id, Some(claim.run_id().0));
        assert_eq!(exact_receipt.attempt_id, Some(claim.attempt_id()));
        for key in [wrong_profile, wrong_response] {
            let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &key)
                .await
                .expect("mismatched receipt should query")
                .expect("mismatched receipt should exist");
            assert_eq!(receipt.state, "pending_reconciliation");
            assert!(receipt.run_id.is_none());
            assert!(receipt.attempt_id.is_none());
        }
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn reclaim_retains_one_match_and_leaves_duplicate_receipts_pending() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let first = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_first_terminal",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        let initial = test
            .service
            .claim_next("reconciler-first-receipt")
            .await
            .expect("initial claim should not fail")
            .expect("accepted submission should be eligible");
        let duplicate = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_duplicate_terminal",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        test.clock.advance_seconds(61);
        let replacement = test
            .service
            .claim_next("reconciler-receipt-reclaim")
            .await
            .expect("expired claim should be reclaimable")
            .expect("replacement claim should exist");
        assert_eq!(
            replacement.reconciliation_generation(),
            initial.reconciliation_generation() + 1
        );
        let first = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &first)
            .await
            .expect("first receipt should query")
            .expect("first receipt should exist");
        assert_eq!(first.state, "matched_pending");
        assert_eq!(first.run_id, Some(replacement.run_id().0));
        let duplicate =
            AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &duplicate)
                .await
                .expect("duplicate receipt should query")
                .expect("duplicate receipt should exist");
        assert_eq!(duplicate.state, "pending_reconciliation");
        assert!(duplicate.run_id.is_none());
        assert!(duplicate.attempt_id.is_none());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_retrieval_binds_current_egress_before_provider_io_and_reclaims_after_expiry()
     {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-retrieval")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let route =
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            route,
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let observation = retrieval
            .retrieve(&claim)
            .await
            .expect("current exact retrieval should succeed");
        assert_eq!(observation.status(), ProviderBackgroundStatus::Queued);
        assert!(observation.events().is_empty());
        assert!(observation.usage().is_none());
        assert_eq!(observation.reconciliation_generation(), 1);
        assert_eq!(test.fixture.mock.request_count(), 2);

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        let retrieval_decision_id = submission
            .retrieval_egress_decision_id
            .expect("retrieval allow should be bound before provider I/O");
        assert_eq!(submission.state, "reconciling");
        assert_eq!(submission.reconciliation_generation, 1);
        let egress = test
            .fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiEgressEventRecord>()
                        .filter(AiEgressEventRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(retrieval_decision_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("retrieval egress audit should query");
        let [egress] = egress.as_slice() else {
            panic!("exactly one retrieval egress event should exist");
        };
        assert_eq!(egress.outcome, "allow");
        assert_eq!(egress.capability, "model_inference");
        assert_eq!(egress.destination, "local-mock");
        assert_eq!(egress.estimated_tokens, 0);
        assert!(matches!(
            test.service
                .release_before_retrieval(&claim, Duration::seconds(5))
                .await,
            Err(AiError::Conflict)
        ));

        test.clock.advance_seconds(61);
        let replacement = test
            .service
            .claim_next("reconciler-retrieval-replacement")
            .await
            .expect("expired retrieval claim should not fail")
            .expect("expired retrieval claim should be reclaimable");
        assert_eq!(replacement.reconciliation_generation(), 2);
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert!(submission.retrieval_egress_decision_id.is_none());
        assert!(!format!("{observation:?}").contains("resp_background_reconciliation_1"));
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn nonterminal_retrieval_releases_with_bounded_backoff() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let receipt = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_nonterminal_hint",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-nonterminal")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let observation = retrieval
            .retrieve(&claim)
            .await
            .expect("queued response should retrieve");
        test.service
            .release_nonterminal(&observation)
            .await
            .expect("nonterminal observation should release");

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "waiting_provider");
        assert_eq!(submission.provider_status.as_deref(), Some("queued"));
        assert_eq!(submission.reconciliation_retry_count, 1);
        assert_eq!(
            submission.reconciliation_next_attempt_at,
            Some(test.clock.now().unix_timestamp() + 1)
        );
        assert!(submission.reconciliation_owner.is_none());
        assert!(submission.reconciliation_lease_expires_at.is_none());
        assert!(submission.retrieval_egress_decision_id.is_none());
        let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
            .await
            .expect("matched receipt should query")
            .expect("matched receipt should exist");
        assert_eq!(receipt.state, "matched_pending");
        assert!(
            test.service
                .claim_next("reconciler-too-early")
                .await
                .expect("early claim scan should succeed")
                .is_none()
        );
        test.clock.advance_seconds(1);
        let replacement = test
            .service
            .claim_next("reconciler-after-backoff")
            .await
            .expect("scheduled claim should not fail")
            .expect("submission should be eligible after backoff");
        assert_eq!(replacement.retry_count(), 1);
        assert_eq!(
            replacement.reconciliation_generation(),
            claim.reconciliation_generation() + 1
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn retryable_retrieval_failure_releases_exact_generation_with_backoff() {
        let test = background_reconciliation_fixture_with_retrieval_failure(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            MockBackgroundRetrievalFailure::Unavailable,
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-unavailable")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let attempt = retrieval
            .retrieve_classified(&claim)
            .await
            .expect("pre-transport retrieval validation should succeed");
        let failure = match attempt {
            AiOpenAiBackgroundRetrievalAttempt::Retryable(failure) => failure,
            other => panic!("unexpected classified retrieval: {other:?}"),
        };
        assert_eq!(
            failure.safe_error_code(),
            "provider_response_retrieval_unavailable"
        );
        assert!(!format!("{failure:?}").contains(test.accepted.provider_response_id()));
        test.service
            .handle_retrieval_failure(&failure)
            .await
            .expect("retryable transport failure should release");

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "waiting_provider");
        assert_eq!(submission.reconciliation_retry_count, 1);
        assert_eq!(
            submission.reconciliation_next_attempt_at,
            Some(test.clock.now().unix_timestamp() + 1)
        );
        assert!(submission.reconciliation_owner.is_none());
        assert!(submission.reconciliation_lease_expires_at.is_none());
        assert!(submission.retrieval_egress_decision_id.is_none());
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "uncertain");
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn nonretryable_retrieval_failure_closes_for_recovery() {
        let test = background_reconciliation_fixture_with_retrieval_failure(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            MockBackgroundRetrievalFailure::CredentialUnavailable,
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-credential-failure")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let attempt = retrieval
            .retrieve_classified(&claim)
            .await
            .expect("pre-transport retrieval validation should succeed");
        let failure = match attempt {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(failure) => failure,
            other => panic!("unexpected classified retrieval: {other:?}"),
        };
        assert_eq!(
            failure.safe_error_code(),
            "provider_response_credential_unavailable"
        );
        test.service
            .handle_retrieval_failure(&failure)
            .await
            .expect("credential failure should close for recovery");

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "recovery_required");
        assert_eq!(
            submission.safe_error_code.as_deref(),
            Some("provider_response_credential_unavailable")
        );
        assert!(submission.retrieval_egress_decision_id.is_some());
        let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            run.error_code.as_deref(),
            Some("provider_response_credential_unavailable")
        );
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "uncertain");
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn retrieval_failure_classification_covers_rate_limit_and_rejection() {
        for (provider_failure, expected_code, retryable) in [
            (
                MockBackgroundRetrievalFailure::RateLimited,
                "provider_response_retrieval_rate_limited",
                true,
            ),
            (
                MockBackgroundRetrievalFailure::Rejected,
                "provider_response_retrieval_rejected",
                false,
            ),
        ] {
            let test = background_reconciliation_fixture_with_retrieval_failure(
                AiOpenAiBackgroundReconciliationWindows::default(),
                AiOpenAiBackgroundReconciliationLimits::default(),
                provider_failure,
            )
            .await;
            test.clock.advance_seconds(10);
            let claim = test
                .service
                .claim_next("reconciler-classification")
                .await
                .expect("claim should not fail")
                .expect("submission should be eligible");
            let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
                test.fixture.database.clone(),
                test.fixture.runtime.clone(),
                test.fixture.audit.clone(),
                Arc::new(test.clock.clone()),
                AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                    .expect("retrieval route should validate"),
                AiOpenAiBackgroundRetrievalLimits::default(),
            );
            let attempt = retrieval
                .retrieve_classified(&claim)
                .await
                .expect("pre-transport retrieval validation should succeed");
            let failure = match (attempt, retryable) {
                (AiOpenAiBackgroundRetrievalAttempt::Retryable(failure), true)
                | (AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(failure), false) => failure,
                (other, _) => panic!("unexpected classified retrieval: {other:?}"),
            };
            assert_eq!(failure.safe_error_code(), expected_code);
            assert!(!format!("{failure:?}").contains(test.accepted.provider_response_id()));
        }
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_terminal_commit_refuses_a_closed_epoch() {
        let test = background_reconciliation_fixture_with_observation(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            Arc::new(AllowAccess),
            ProviderBackgroundObservation::new(
                ProviderBackgroundStatus::Completed,
                vec![ProviderEvent::TextDelta {
                    text: "terminal background output".to_owned(),
                }],
                Some(ProviderBackgroundUsage::new(12, 5, 3)),
            )
            .expect("terminal observation should validate"),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-closed-epoch")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let observation = retrieval
            .retrieve(&claim)
            .await
            .expect("terminal response should retrieve");
        let terminal = OrmAiOpenAiBackgroundTerminalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(test.clock.clone()),
            AiProviderOutputLimits::default(),
            Duration::minutes(5),
        )
        .expect("terminal service limits should validate")
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);

        // The gate stays open in memory; only the store's epoch closes.
        crate::orm_runtime_recovery::close_test_epoch(&test.fixture.database).await;
        assert!(test.fixture.runtime.start_gate().is_ready());
        assert!(matches!(
            terminal.commit(&observation).await,
            Err(AiError::RuntimeNotReady)
        ));
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_ne!(submission.state, "completed");
        assert!(submission.reconciled_at.is_none());
        assert!(matches!(
            test.service.heartbeat(&claim).await,
            Err(AiError::RuntimeNotReady)
        ));
    }

    /// A default-built terminal service on a database without an entity
    /// policy refuses to commit and leaves nothing behind: the same
    /// observation still commits in full once the host opts in.
    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn default_terminal_service_without_host_policy_fails_closed() {
        let test = background_reconciliation_fixture_with_observation(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            Arc::new(AllowAccess),
            ProviderBackgroundObservation::new(
                ProviderBackgroundStatus::Completed,
                vec![ProviderEvent::TextDelta {
                    text: "terminal background output".to_owned(),
                }],
                Some(ProviderBackgroundUsage::new(12, 5, 3)),
            )
            .expect("terminal observation should validate"),
        )
        .await;
        assert!(test.fixture.database.entity_policy().is_none());
        insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_000_terminal_closed",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-terminal-closed")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let observation = retrieval
            .retrieve(&claim)
            .await
            .expect("terminal response should retrieve");
        let terminal = OrmAiOpenAiBackgroundTerminalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(test.clock.clone()),
            AiProviderOutputLimits::default(),
            Duration::minutes(5),
        )
        .expect("terminal service limits should validate");
        terminal
            .commit(&observation)
            .await
            .expect_err("commit must fail without a host policy or opt-in");
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_ne!(submission.state, "completed");
        assert!(submission.reconciled_at.is_none());
        let outcome = terminal
            .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository)
            .commit(&observation)
            .await
            .expect("the opted-in service should commit");
        assert!(
            matches!(outcome, AiOpenAiBackgroundTerminalOutcome::Completed { .. }),
            "{outcome:?}"
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn terminal_completion_commits_one_protected_exactly_once_graph() {
        let usage = ProviderBackgroundUsage::new(12, 5, 3);
        let test = background_reconciliation_fixture_with_observation(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            Arc::new(AllowAccess),
            ProviderBackgroundObservation::new(
                ProviderBackgroundStatus::Completed,
                vec![ProviderEvent::TextDelta {
                    text: "terminal background output".to_owned(),
                }],
                Some(usage),
            )
            .expect("terminal observation should validate"),
        )
        .await;
        let receipt = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_000_terminal_completion",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        let duplicate_receipt = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_999_terminal_duplicate",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-terminal")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let observation = retrieval
            .retrieve(&claim)
            .await
            .expect("terminal response should retrieve");
        let terminal = OrmAiOpenAiBackgroundTerminalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(test.clock.clone()),
            AiProviderOutputLimits::default(),
            Duration::minutes(5),
        )
        .expect("terminal service limits should validate")
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
        let outcome = terminal
            .commit(&observation)
            .await
            .expect("terminal graph should commit");
        let message_id = match outcome {
            AiOpenAiBackgroundTerminalOutcome::Completed { message_id } => message_id,
            other => panic!("unexpected terminal outcome: {other:?}"),
        };
        assert_eq!(
            terminal
                .commit(&observation)
                .await
                .expect("exact terminal retry should validate"),
            AiOpenAiBackgroundTerminalOutcome::AlreadyReconciled
        );

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "completed");
        assert_eq!(submission.provider_status.as_deref(), Some("completed"));
        assert_eq!(submission.terminal_message_id, Some(message_id));
        assert!(submission.reconciled_at.is_some());
        let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::Completed.as_str());
        assert_eq!(run.latest_checkpoint_id, Some(message_id));
        let (terminal_events, terminal_inbox_events) = test
            .fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let events = tx
                        .query::<AiSessionEventRecord>()
                        .limit(16)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let inbox = tx
                        .query::<AiInboxEventRecord>()
                        .limit(16)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((
                        events
                            .into_iter()
                            .filter(|event| event.event_type == "run_completed")
                            .collect::<Vec<_>>(),
                        inbox
                            .into_iter()
                            .filter(|event| event.event_type == "run_completed")
                            .collect::<Vec<_>>(),
                    ))
                })
            })
            .await
            .expect("terminal events should query");
        assert_eq!(terminal_events.len(), 1);
        assert_eq!(terminal_events[0].run_id, Some(run.id));
        assert_eq!(terminal_inbox_events.len(), 1);
        assert_eq!(terminal_inbox_events[0].session_id, Some(run.session_id));
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "committed");
        assert_eq!(budget.actual_input_tokens, Some(12));
        assert_eq!(budget.actual_cached_input_tokens, Some(3));
        assert_eq!(budget.actual_output_tokens, Some(5));
        assert_eq!(budget.actual_runs, Some(1));
        let message = AiMessageRecord::find_by_id(&test.fixture.database, &message_id)
            .await
            .expect("message lookup should succeed")
            .expect("assistant message should exist");
        assert_eq!(message.message_role, "assistant");
        assert_eq!(message.completion_state, "complete");
        assert_eq!(message.block_count, 1);
        let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
            .await
            .expect("receipt should query")
            .expect("receipt should exist");
        assert!(
            matches!(receipt.state.as_str(), "processed" | "duplicate_terminal"),
            "one exact receipt is primary and the other is a duplicate"
        );
        assert!(receipt.processed_at.is_some());
        let duplicate =
            AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &duplicate_receipt)
                .await
                .expect("duplicate receipt should query")
                .expect("duplicate receipt should exist");
        assert!(
            matches!(duplicate.state.as_str(), "processed" | "duplicate_terminal"),
            "one exact receipt is primary and the other is a duplicate"
        );
        assert_ne!(receipt.state, duplicate.state);
        assert_eq!(duplicate.run_id, Some(test.fixture.lease.run_id().0));
        assert_eq!(duplicate.attempt_id, Some(test.fixture.lease.attempt_id()));
        assert_eq!(test.fixture.mock.request_count(), 2);
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn conflicting_matched_terminal_receipt_closes_without_budget_release() {
        let test = background_reconciliation_fixture_with_observation(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            Arc::new(AllowAccess),
            ProviderBackgroundObservation::new(
                ProviderBackgroundStatus::Completed,
                vec![ProviderEvent::TextDelta {
                    text: "must not persist".to_owned(),
                }],
                Some(ProviderBackgroundUsage::new(4, 2, 0)),
            )
            .expect("terminal observation should validate"),
        )
        .await;
        let receipt = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_conflicting_terminal",
            "response_failed",
            test.accepted.provider_response_id(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-conflicting-receipt")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let observation = retrieval
            .retrieve(&claim)
            .await
            .expect("authoritative response should retrieve");
        let terminal = OrmAiOpenAiBackgroundTerminalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(test.clock.clone()),
            AiProviderOutputLimits::default(),
            Duration::minutes(5),
        )
        .expect("terminal service limits should validate")
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
        assert_eq!(
            terminal
                .commit(&observation)
                .await
                .expect("receipt conflict should close deterministically"),
            AiOpenAiBackgroundTerminalOutcome::RecoveryRequired
        );
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "recovery_required");
        assert_eq!(
            submission.safe_error_code.as_deref(),
            Some("provider_terminal_receipt_conflict")
        );
        assert!(submission.terminal_message_id.is_none());
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "uncertain");
        assert!(budget.actual_runs.is_none());
        let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
            .await
            .expect("receipt should query")
            .expect("receipt should exist");
        assert_eq!(receipt.state, "recovery_required");
        assert_eq!(
            receipt.safe_error_code.as_deref(),
            Some("provider_terminal_receipt_conflict")
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn failed_incomplete_and_cancelled_responses_commit_without_output() {
        for (status, receipt_kind, expected_submission_state, expected_error) in [
            (
                ProviderBackgroundStatus::Failed,
                "response_failed",
                "failed",
                "provider_response_failed",
            ),
            (
                ProviderBackgroundStatus::Incomplete,
                "response_incomplete",
                "failed",
                "provider_response_incomplete",
            ),
            (
                ProviderBackgroundStatus::Cancelled,
                "response_cancelled",
                "cancelled",
                "provider_response_cancelled",
            ),
        ] {
            let test = background_reconciliation_fixture_with_observation(
                AiOpenAiBackgroundReconciliationWindows::default(),
                AiOpenAiBackgroundReconciliationLimits::default(),
                Arc::new(AllowAccess),
                ProviderBackgroundObservation::new(
                    status,
                    Vec::new(),
                    Some(ProviderBackgroundUsage::new(7, 1, 2)),
                )
                .expect("terminal observation should validate"),
            )
            .await;
            insert_background_receipt(
                &test,
                test.accepted.provider_profile_id(),
                &format!("evt_{expected_error}"),
                receipt_kind,
                test.accepted.provider_response_id(),
            )
            .await;
            test.clock.advance_seconds(10);
            let claim = test
                .service
                .claim_next(&format!("reconciler-{expected_submission_state}"))
                .await
                .expect("claim should not fail")
                .expect("submission should be eligible");
            let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
                test.fixture.database.clone(),
                test.fixture.runtime.clone(),
                test.fixture.audit.clone(),
                Arc::new(test.clock.clone()),
                AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                    .expect("retrieval route should validate"),
                AiOpenAiBackgroundRetrievalLimits::default(),
            );
            let observation = retrieval
                .retrieve(&claim)
                .await
                .expect("terminal response should retrieve");
            let terminal = OrmAiOpenAiBackgroundTerminalService::new(
                test.fixture.database.clone(),
                test.fixture.runtime.clone(),
                Arc::new(TestUsageAccounting),
                Arc::new(test.clock.clone()),
                AiProviderOutputLimits::default(),
                Duration::minutes(5),
            )
            .expect("terminal service limits should validate")
            .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
            let outcome = terminal
                .commit(&observation)
                .await
                .expect("terminal response should commit");
            match status {
                ProviderBackgroundStatus::Failed | ProviderBackgroundStatus::Incomplete => {
                    assert_eq!(outcome, AiOpenAiBackgroundTerminalOutcome::Failed);
                }
                ProviderBackgroundStatus::Cancelled => {
                    assert_eq!(outcome, AiOpenAiBackgroundTerminalOutcome::Cancelled);
                }
                _ => unreachable!("test cases are terminal failures or cancellation"),
            }
            let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
                &test.fixture.database,
                &test.accepted.submission_id(),
            )
            .await
            .expect("submission lookup should succeed")
            .expect("submission should exist");
            assert_eq!(submission.state, expected_submission_state);
            assert_eq!(submission.safe_error_code.as_deref(), Some(expected_error));
            assert!(submission.terminal_message_id.is_none());
            let run =
                AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
                    .await
                    .expect("run lookup should succeed")
                    .expect("run should exist");
            assert_eq!(run.error_code.as_deref(), Some(expected_error));
            let budget = AiBudgetReservationRecord::find_by_id(
                &test.fixture.database,
                &test.accepted.budget_reservation_id().0,
            )
            .await
            .expect("budget lookup should succeed")
            .expect("budget should exist");
            assert_eq!(budget.state, "committed");
            assert_eq!(budget.actual_runs, Some(1));
        }
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_retrieval_rejects_route_swap_without_provider_io() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-route-swap")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let route =
            AiOpenAiBackgroundRetrievalRoute::new("swapped-profile", "local-mock", "retrieval-v1")
                .expect("synthetic route should validate");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            route,
            AiOpenAiBackgroundRetrievalLimits::default(),
        );

        assert!(matches!(
            retrieval.retrieve(&claim).await,
            Err(AiError::EgressDenied)
        ));
        assert_eq!(test.fixture.mock.request_count(), 1);
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert!(submission.retrieval_egress_decision_id.is_none());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_retrieval_rechecks_access_after_egress_audit_before_provider_io() {
        let access_allowed = Arc::new(AtomicBool::new(true));
        let test = background_reconciliation_fixture_with_access(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            Arc::new(RevocableAccess(access_allowed.clone())),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-revoked-access")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let route =
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            Arc::new(RevokeAccessAfterAudit {
                audit: test.fixture.audit.clone(),
                access_allowed,
            }),
            Arc::new(test.clock.clone()),
            route,
            AiOpenAiBackgroundRetrievalLimits::default(),
        );

        assert!(matches!(
            retrieval.retrieve(&claim).await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(test.fixture.mock.request_count(), 1);
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert!(submission.retrieval_egress_decision_id.is_none());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn expired_reconciliation_claim_is_reclaimed_with_a_new_generation() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let stale = test
            .service
            .claim_next("reconciler-stale")
            .await
            .expect("first claim should not fail")
            .expect("submission should be eligible");
        test.clock.advance_seconds(61);
        let replacement = test
            .service
            .claim_next("reconciler-replacement")
            .await
            .expect("expired reclaim should not fail")
            .expect("expired claim should be reclaimable");
        assert_eq!(
            replacement.reconciliation_generation(),
            stale.reconciliation_generation() + 1
        );
        assert_eq!(replacement.worker_id(), "reconciler-replacement");
        assert_eq!(replacement.retry_count(), stale.retry_count());
        assert!(matches!(
            test.service.heartbeat(&stale).await,
            Err(AiError::Conflict)
        ));
        assert!(matches!(
            test.service
                .release_before_retrieval(&stale, Duration::seconds(5))
                .await,
            Err(AiError::Conflict)
        ));
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn heartbeat_rotates_claim_and_only_current_claim_can_release() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let original = test
            .service
            .claim_next("reconciler-heartbeat")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        test.clock.advance_seconds(10);
        let renewed = test
            .service
            .heartbeat(&original)
            .await
            .expect("current claim should renew");
        assert_eq!(
            renewed.reconciliation_generation(),
            original.reconciliation_generation()
        );
        assert!(
            renewed.reconciliation_lease_expires_at() > original.reconciliation_lease_expires_at()
        );
        assert!(matches!(
            test.service
                .release_before_retrieval(&original, Duration::seconds(5))
                .await,
            Err(AiError::Conflict)
        ));

        test.service
            .release_before_retrieval(&renewed, Duration::seconds(30))
            .await
            .expect("current pre-retrieval claim should release");
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "waiting_provider");
        assert!(submission.reconciliation_owner.is_none());
        assert_eq!(
            submission.reconciliation_generation,
            renewed.reconciliation_generation()
        );
        assert!(submission.reconciliation_lease_expires_at.is_none());
        assert_eq!(
            submission.reconciliation_next_attempt_at,
            Some(test.clock.now().unix_timestamp() + 30)
        );
        assert_eq!(submission.reconciliation_retry_count, 1);
        let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::WaitingProvider.as_str());
        assert_eq!(run.attempt_id, Some(test.fixture.lease.attempt_id()));

        test.clock.advance_seconds(30);
        let replacement = test
            .service
            .claim_next("reconciler-after-release")
            .await
            .expect("scheduled claim should not fail")
            .expect("released submission should become eligible");
        assert_eq!(
            replacement.reconciliation_generation(),
            renewed.reconciliation_generation() + 1
        );
        assert_eq!(replacement.retry_count(), 1);
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn release_closes_retry_exhaustion_and_the_response_deadline() {
        let no_retry_limits = AiOpenAiBackgroundReconciliationLimits::new(
            Duration::seconds(10),
            Duration::minutes(1),
            16,
            0,
            4,
        )
        .expect("zero-retry worker limits should validate");
        let no_retry = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            no_retry_limits,
        )
        .await;
        let claim = no_retry
            .service
            .claim_next("reconciler-no-retry")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        no_retry
            .service
            .release_before_retrieval(&claim, Duration::seconds(1))
            .await
            .expect("retry exhaustion should close for recovery");
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &no_retry.fixture.database,
            &no_retry.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "recovery_required");
        assert_eq!(
            submission.safe_error_code.as_deref(),
            Some("provider_response_retry_exhausted")
        );
        let run = AiRunRecord::find_by_id(
            &no_retry.fixture.database,
            &no_retry.fixture.lease.run_id().0,
        )
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());

        let deadline = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::seconds(30),
                Duration::seconds(30),
            )
            .expect("short reconciliation windows should validate"),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let claim = deadline
            .service
            .claim_next("reconciler-deadline")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        assert_eq!(
            claim.reconciliation_lease_expires_at(),
            claim.reconciliation_deadline()
        );
        deadline
            .service
            .release_before_retrieval(&claim, Duration::seconds(30))
            .await
            .expect("deadline exhaustion should close for recovery");
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &deadline.fixture.database,
            &deadline.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "recovery_required");
        assert_eq!(
            submission.safe_error_code.as_deref(),
            Some("provider_response_deadline_exhausted")
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn expired_deadline_closure_is_atomic_and_idempotent() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::seconds(30),
                Duration::seconds(30),
            )
            .expect("short reconciliation windows should validate"),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let receipt = insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            "evt_expired_deadline",
            "response_completed",
            test.accepted.provider_response_id(),
        )
        .await;
        test.service
            .claim_next("reconciler-expiring")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        test.clock.advance_seconds(31);
        assert_eq!(
            test.service
                .close_expired()
                .await
                .expect("expired closure should succeed"),
            1
        );
        assert_eq!(
            test.service
                .close_expired()
                .await
                .expect("repeated closure should be idempotent"),
            0
        );

        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "recovery_required");
        assert_eq!(
            submission.safe_error_code.as_deref(),
            Some("provider_response_deadline_expired")
        );
        assert!(submission.reconciliation_owner.is_none());
        assert!(submission.reconciliation_lease_expires_at.is_none());
        assert!(submission.reconciliation_next_attempt_at.is_none());
        let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            run.error_code.as_deref(),
            Some("provider_response_deadline_expired")
        );
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should remain durable");
        assert_eq!(budget.state, "uncertain");
        let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
            .await
            .expect("receipt should query")
            .expect("receipt should exist");
        assert_eq!(receipt.state, "recovery_required");
        assert_eq!(
            receipt.safe_error_code.as_deref(),
            Some("provider_response_deadline_expired")
        );
        let outcomes = test
            .fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiRunAttemptOutcomeRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("attempt outcomes should query");
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            outcomes[0].outcome_code,
            "provider_response_deadline_expired"
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn migrated_row_without_a_deadline_remains_unclaimable() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let submission_id = test.accepted.submission_id();
        test.fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let submission = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &submission.id,
                            submission.row_version,
                            AiProviderBackgroundSubmissionRecordWhereInput::default(),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                reconciliation_deadline: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("generated ORM should model a migrated legacy row");
        assert!(
            test.service
                .claim_next("reconciler-migrated-row")
                .await
                .expect("legacy-row scan should not fail")
                .is_none()
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn extended_response_deadline_fails_closed_before_claiming() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        assert!(!test.accepted.provider_store());
        let submission_id = test.accepted.submission_id();
        test.fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let submission = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let submitted_at = submission
                        .submitted_at
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &submission.id,
                            submission.row_version,
                            AiProviderBackgroundSubmissionRecordWhereInput::default(),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                reconciliation_deadline: Some(Some(submitted_at + 601)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("generated ORM should mutate the adversarial deadline");
        assert!(matches!(
            test.service
                .claim_next("reconciler-extended-deadline")
                .await,
            Err(AiError::PersistenceFailed)
        ));
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn malformed_supporting_graph_fails_closed_before_claiming() {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let run_id = test.fixture.lease.run_id();
        test.fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let run = tx
                        .find_by_id::<AiRunRecord>(&run_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            AiRunRecordWhereInput::default(),
                            UpdateAiRunRecordInput {
                                latest_checkpoint_id: Some(Some(Uuid::new_v4())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("generated ORM should mutate the adversarial graph");
        assert!(matches!(
            test.service.claim_next("reconciler-malformed-graph").await,
            Err(AiError::PersistenceFailed)
        ));
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, "waiting_provider");
        assert_eq!(submission.reconciliation_generation, 0);
        assert!(submission.reconciliation_owner.is_none());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_submission_releases_budget_when_egress_audit_fails() {
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            });
        let fixture = fixture_with_provider(mock).await;
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            Arc::new(FailAudit),
            Arc::new(SystemClock),
        );

        assert!(matches!(
            service
                .submit(&fixture.lease, background_plan(&fixture))
                .await,
            Err(AiError::PersistenceFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
        let submissions = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderBackgroundSubmissionRecord>()
                        .limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("background submissions should query");
        assert!(submissions.is_empty());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_submission_releases_budget_when_prepare_fence_is_stale() {
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            });
        let fixture = fixture_with_provider(mock).await;
        fixture
            .run_service
            .heartbeat(&fixture.lease)
            .await
            .expect("test heartbeat should invalidate the original row version");
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        );

        assert!(matches!(
            service
                .submit(&fixture.lease, background_plan(&fixture))
                .await,
            Err(AiError::Conflict)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
        let submissions = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderBackgroundSubmissionRecord>()
                        .limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("background submissions should query");
        assert!(submissions.is_empty());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_submission_requires_an_explicit_output_ceiling() {
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            });
        let fixture = fixture_with_provider(mock).await;
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        );
        let mut plan = background_plan(&fixture);
        plan.request.maximum_output_tokens = None;

        assert!(matches!(
            service.submit(&fixture.lease, plan).await,
            Err(AiError::Conflict)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        let reservations = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiBudgetReservationRecord>()
                        .limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("budget reservations should query");
        assert!(reservations.is_empty());
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn background_submission_heartbeats_while_waiting_for_acknowledgement() {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission("resp_background_heartbeat_1", "queued", now)
            .with_background_delay(std::time::Duration::from_millis(1_200));
        let fixture = fixture_with_provider(mock).await;
        let before = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        let short_run_service = OrmAiRunService::new(
            fixture.database.clone(),
            Arc::new(SystemClock),
            AiRunServiceLimits::new(Duration::seconds(3), Duration::hours(1), 16, 2, 8)
                .expect("short test lease should validate"),
        );
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            short_run_service,
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        );

        service
            .submit(&fixture.lease, background_plan(&fixture))
            .await
            .expect("slow acknowledgement should retain its exact fence");
        assert_eq!(fixture.mock.request_count(), 1);
        let after = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(after.state, AiRunState::WaitingProvider.as_str());
        assert!(after.row_version >= before.row_version + 3);
    }

    #[cfg(feature = "provider-openai-core")]
    #[test]
    fn background_reconciliation_windows_are_strictly_bounded() {
        assert_eq!(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationWindows::new(Duration::minutes(5), Duration::days(29),)
                .expect("default windows should validate")
        );
        assert!(
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::minutes(10),
                Duration::days(30),
            )
            .is_ok()
        );
        for invalid in [
            AiOpenAiBackgroundReconciliationWindows::new(Duration::ZERO, Duration::days(1)),
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::milliseconds(999),
                Duration::days(1),
            ),
            AiOpenAiBackgroundReconciliationWindows::new(Duration::minutes(1), Duration::ZERO),
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::minutes(10) + Duration::SECOND,
                Duration::days(1),
            ),
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::minutes(1),
                Duration::days(30) + Duration::SECOND,
            ),
        ] {
            assert!(matches!(invalid, Err(AiError::InvalidConfiguration(_))));
        }
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn future_provider_timestamp_cannot_extend_reconciliation_window() {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission("resp_background_future_1", "queued", now + 3_600);
        let fixture = fixture_with_provider(mock).await;
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        )
        .with_reconciliation_windows(
            AiOpenAiBackgroundReconciliationWindows::new(
                Duration::seconds(30),
                Duration::seconds(30),
            )
            .expect("test reconciliation windows should validate"),
        );

        let accepted = service
            .submit(&fixture.lease, background_plan(&fixture))
            .await
            .expect("future-skewed timestamp should not extend the local window");
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &fixture.database,
            &accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        let submitted_at = submission
            .submitted_at
            .expect("accepted submission should record local time");
        assert_eq!(submission.reconciliation_deadline, Some(submitted_at + 30));
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn prior_background_schema_migrates_to_reconciliation_claim_fields() {
        let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        let module = AiSchemaModule;
        let mut prior_entities = module
            .entities()
            .iter()
            .copied()
            .filter(|entity| entity.table_name != "graphql_orm_ai_provider_background_submissions")
            .collect::<Vec<_>>();
        prior_entities.push(LegacyProviderBackgroundSubmissionRecord::metadata());
        let prior_plan = database
            .schema()
            .plan_migration_to_entities(
                "provider-background-prior-v1",
                "prior AI schema",
                &prior_entities,
            )
            .await
            .expect("prior AI schema should plan");
        database
            .schema()
            .apply_migration(&prior_plan, ApplyOptions::default())
            .await
            .expect("prior AI schema should apply");

        let current_plan = database
            .schema()
            .plan_migration_to_entities(
                "provider-background-current-v1",
                "current AI schema",
                module.entities(),
            )
            .await
            .expect("current AI schema should plan");
        database
            .schema()
            .apply_migration(&current_plan, ApplyOptions::default())
            .await
            .expect("background submission table should migrate without row rewrites");
        crate::orm_runtime_recovery::open_test_epoch(&database).await;
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn malformed_background_acknowledgement_closes_run_for_manual_recovery() {
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission(
                "invalid-response-id",
                "queued",
                OffsetDateTime::now_utc().unix_timestamp(),
            );
        let fixture = fixture_with_provider(mock).await;
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        );

        assert!(matches!(
            service
                .submit(&fixture.lease, background_plan(&fixture))
                .await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 1);
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            run.error_code.as_deref(),
            Some("provider_acknowledgement_not_persisted")
        );
        assert!(run.lease_owner.is_none());
        assert!(run.lease_expires_at.is_none());
        assert!(run.lease_heartbeat_at.is_none());

        let submissions = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderBackgroundSubmissionRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("submission should query");
        assert_eq!(submissions.len(), 1);
        assert_eq!(submissions[0].state, "recovery_required");
        assert_eq!(
            submissions[0].safe_error_code.as_deref(),
            Some("provider_acknowledgement_not_persisted")
        );
        assert!(submissions[0].provider_response_id.is_none());
        assert!(submissions[0].provider_status.is_none());
        let reservation = AiBudgetReservationRecord::find_by_id(
            &fixture.database,
            &submissions[0].budget_reservation_id,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(reservation.state, "uncertain");

        let outcomes = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiRunAttemptOutcomeRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("attempt outcomes should query");
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].attempt_id, fixture.lease.attempt_id());
        assert_eq!(
            outcomes[0].final_state,
            AiRunState::RecoveryRequired.as_str()
        );
        assert_eq!(
            outcomes[0].outcome_code,
            "provider_acknowledgement_not_persisted"
        );
    }

    #[cfg(feature = "provider-openai-core")]
    #[tokio::test]
    async fn swapped_background_acknowledgement_binding_requires_manual_recovery() {
        let mock = MockProvider::new(Vec::new())
            .with_kind(ProviderKind::OpenAi)
            .with_capabilities(ProviderCapabilities {
                background: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            })
            .with_background_submission(
                "resp_background_swapped_1",
                "queued",
                OffsetDateTime::now_utc().unix_timestamp(),
            )
            .with_background_binding("swapped-model", 100, true);
        let fixture = fixture_with_provider(mock).await;
        let service = OrmAiOpenAiBackgroundSubmissionService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
        );

        assert!(matches!(
            service
                .submit(&fixture.lease, background_plan(&fixture))
                .await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 1);
        let submissions = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderBackgroundSubmissionRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("submission should query");
        assert_eq!(submissions.len(), 1);
        assert_eq!(submissions[0].state, "recovery_required");
        assert!(submissions[0].provider_store.is_none());
        assert!(submissions[0].provider_response_id.is_none());
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    fn web_search_plan(fixture: &Fixture, maximum_builtin_tool_calls: u64) -> AiProviderCallPlan {
        let mut base = plan(fixture);
        base.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
            domains: crate::ModelWebSearchDomainPolicy::AllowedDomains {
                domains: vec!["example.com".to_owned()],
            },
        }];
        base.request.maximum_builtin_tool_calls = Some(maximum_builtin_tool_calls);
        base.budget.estimate.tool_units = maximum_builtin_tool_calls;
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        let mut web_search_manifest = base.transfers[0].clone();
        web_search_manifest.capability = AiEgressCapability::WebSearch;
        base.transfers.push(web_search_manifest);
        AiProviderCallPlan::new(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
        )
        .expect("web-search provider plan should validate")
    }

    fn tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("tool should be registered");
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let mut base = plan(fixture);
        base.request.tools = vec![ModelToolDefinition {
            tool_id: descriptor.id.as_str().to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: descriptor.fingerprint.clone(),
            description: descriptor.description.clone(),
            parameters: descriptor.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        }];
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        AiProviderCallPlan::new_with_tools(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            &policy,
        )
        .expect("registered enabled read-only tool plan should validate")
    }

    fn dynamic_web_search_plan(
        fixture: &Fixture,
        maximum_builtin_tool_calls: u64,
    ) -> AiProviderCallPlan {
        let mut base = tool_plan(fixture);
        base.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
            domains: crate::ModelWebSearchDomainPolicy::AllowedDomains {
                domains: vec!["example.com".to_owned()],
            },
        }];
        base.request.maximum_builtin_tool_calls = Some(maximum_builtin_tool_calls);
        base.budget.estimate.tool_units = maximum_builtin_tool_calls;
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        let mut web_search_manifest = base.transfers[0].clone();
        web_search_manifest.capability = AiEgressCapability::WebSearch;
        base.transfers.push(web_search_manifest);
        AiProviderCallPlan::new_with_tools(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            &static_read_policy(fixture),
        )
        .expect("dynamic-tool and web-search provider plan should validate")
    }

    fn static_read_policy(fixture: &Fixture) -> AiToolPolicySet {
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("static read tool should be registered");
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        policy
    }

    fn mixed_read_definitions(fixture: &Fixture) -> Vec<ModelToolDefinition> {
        let static_id = AiToolId::parse("records.read").expect("tool ID should parse");
        let generated_id = fixture
            .generated_query_id
            .as_ref()
            .expect("mixed fixture should expose its generated query");
        vec![
            fixture
                .runtime
                .tool_catalog()
                .read_only_model_definition(&static_id, "records_read")
                .expect("static read definition should project"),
            fixture
                .runtime
                .tool_catalog()
                .query_capability_model_definition(generated_id, "generated_record")
                .expect("generated query definition should project"),
        ]
    }

    fn mixed_read_plan(fixture: &Fixture) -> AiProviderCallPlan {
        read_capability_plan_with(
            fixture,
            mixed_read_definitions(fixture),
            &static_read_policy(fixture),
            &fixture.generated_target_policy,
        )
        .expect("mixed read capability plan should validate")
    }

    fn read_rule_binding_snapshot(
        plan: &AiProviderCallPlan,
    ) -> Vec<(String, ToolMaturity, AiApprovalRule)> {
        plan.tool_rule_bindings
            .iter()
            .map(|binding| {
                (
                    binding.fingerprint.clone(),
                    binding.maturity,
                    binding.approval,
                )
            })
            .collect()
    }

    fn read_capability_plan_with(
        fixture: &Fixture,
        definitions: Vec<ModelToolDefinition>,
        static_policy: &AiToolPolicySet,
        generated_targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<AiProviderCallPlan, AiError> {
        let mut base = plan(fixture);
        base.request.tools = definitions;
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        AiProviderCallPlan::new_with_read_capabilities(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            static_policy,
            generated_targets,
        )
    }

    fn static_read_request(fixture: &Fixture, correlation_id: &str) -> ToolGraphqlRequest {
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("static read tool should be registered");
        let contract = descriptor
            .graphql_contract
            .clone()
            .expect("static read tool should bind GraphQL");
        ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables: json!({"recordId": correlation_id}),
            invocation: GraphqlInvocationContext {
                run_id: fixture.lease.run_id(),
                tool_call_id: AiToolCallId::new(),
                scope: fixture.scope.clone(),
                correlation_id: correlation_id.to_owned(),
                causation_id: correlation_id.to_owned(),
                delegation_reference: None,
                idempotency_key: None,
            },
        }
    }

    fn generated_read_plan() -> serde_json::Value {
        json!({
            "arguments": {"recordId": "generated-1"},
            "fields": {"recordId": true, "subject": true},
            "relationships": {}
        })
    }

    fn generated_read_invocation(
        fixture: &Fixture,
        correlation_id: &str,
    ) -> GraphqlInvocationContext {
        GraphqlInvocationContext {
            run_id: fixture.lease.run_id(),
            tool_call_id: AiToolCallId::new(),
            scope: fixture.scope.clone(),
            correlation_id: correlation_id.to_owned(),
            causation_id: correlation_id.to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        }
    }

    #[tokio::test]
    async fn mixed_read_plan_classifies_each_definition_without_policy_fallthrough() {
        let fixture = fixture(Vec::new()).await;
        let plan = mixed_read_plan(&fixture);
        assert_eq!(plan.request.tools.len(), 2);
        assert_eq!(plan.tool_rule_bindings.len(), 2);
        assert!(plan.tool_rule_bindings.iter().all(|binding| {
            binding.maturity == ToolMaturity::ReadOnly && binding.approval == AiApprovalRule::None
        }));

        let definitions = mixed_read_definitions(&fixture);
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                definitions.clone(),
                &AiToolPolicySet::new(ToolMaturity::ReadOnly),
                &fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));
        let mut static_policy_with_generated_id = static_read_policy(&fixture);
        static_policy_with_generated_id.bind(AiToolPolicyBinding {
            tool_id: fixture
                .generated_query_id
                .clone()
                .expect("generated query ID should exist"),
            fingerprint: fixture
                .generated_query_fingerprint
                .clone()
                .expect("generated query fingerprint should exist"),
            enabled: true,
        });
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                definitions.clone(),
                &static_policy_with_generated_id,
                &AiGeneratedGraphqlTargetPolicySet::new(),
            ),
            Err(AiError::Forbidden)
        ));

        let mut unknown = definitions.clone();
        unknown[0].tool_id = "unregistered.read".to_owned();
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                unknown,
                &static_read_policy(&fixture),
                &fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));

        let mut kind_confused = definitions.clone();
        kind_confused[0].tool_id = definitions[1].tool_id.clone();
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                kind_confused,
                &static_read_policy(&fixture),
                &fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));

        let mut stale_static = definitions.clone();
        stale_static[0].fingerprint = "0".repeat(64);
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                stale_static,
                &static_read_policy(&fixture),
                &fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));

        let mut stale_generated = definitions;
        stale_generated[1].fingerprint = "f".repeat(64);
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                stale_generated,
                &static_read_policy(&fixture),
                &fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));

        let (query_semantics, query_catalog) = generated_query_catalog();
        let query_capability = query_catalog
            .capabilities()
            .next()
            .expect("one generated query should compile");
        for (schema_fingerprint, semantic_fingerprint) in [
            ("a".repeat(64), query_semantics.fingerprint.clone()),
            (
                query_catalog.finished_schema_fingerprint().to_owned(),
                "b".repeat(64),
            ),
        ] {
            let mut stale_target = AiGeneratedGraphqlTargetPolicySet::new();
            stale_target
                .bind(
                    AiGeneratedGraphqlTargetPolicyBinding::new(
                        query_capability.target_id().clone(),
                        schema_fingerprint,
                        semantic_fingerprint,
                    )
                    .expect("stale target binding should remain structurally valid")
                    .allow_queries(),
                )
                .expect("stale target should bind once");
            assert!(matches!(
                read_capability_plan_with(
                    &fixture,
                    mixed_read_definitions(&fixture),
                    &static_read_policy(&fixture),
                    &stale_target,
                ),
                Err(AiError::Forbidden)
            ));
        }
    }

    #[tokio::test]
    async fn mixed_read_plan_rejects_registered_generated_mutations() {
        let automatic_fixture = automatic_mutation_fixture().await;
        let mutation_id = automatic_fixture
            .automatic_mutation_id
            .as_ref()
            .expect("automatic mutation should be registered");
        let definition = automatic_fixture
            .runtime
            .tool_catalog()
            .mutation_capability_model_definition(mutation_id, "create_record")
            .expect("mutation definition should project");
        assert!(matches!(
            read_capability_plan_with(
                &automatic_fixture,
                vec![definition],
                &AiToolPolicySet::new(ToolMaturity::ReadOnly),
                &automatic_fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));

        let read_fixture = fixture(Vec::new()).await;
        let mutation = read_fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
            .expect("static mutation should be registered");
        let definition = ModelToolDefinition {
            tool_id: mutation.id.as_str().to_owned(),
            provider_name: "records_update".to_owned(),
            fingerprint: mutation.fingerprint.clone(),
            description: mutation.description.clone(),
            parameters: mutation.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        };
        let mut static_policy = AiToolPolicySet::new(ToolMaturity::SupervisedWrite);
        static_policy.bind(AiToolPolicyBinding {
            tool_id: mutation.id.clone(),
            fingerprint: mutation.fingerprint.clone(),
            enabled: true,
        });
        assert!(matches!(
            read_capability_plan_with(
                &read_fixture,
                vec![definition],
                &static_policy,
                &read_fixture.generated_target_policy,
            ),
            Err(AiError::Forbidden)
        ));
    }

    #[tokio::test]
    async fn mixed_read_plan_rejects_registered_subscriptions_and_duplicate_ids() {
        let fixture = fixture(Vec::new()).await;
        let subscription_catalog = generated_subscription_catalog();
        let subscription = subscription_catalog
            .capabilities()
            .next()
            .expect("one subscription capability should compile");
        let mut subscription_tools = AiToolCatalog::new();
        subscription_tools
            .register_subscription_capability_catalog(&subscription_catalog)
            .expect("subscription capability should register");
        let definition = subscription_tools
            .subscription_capability_model_definition(subscription.id(), "record_changed")
            .expect("subscription definition should project");
        let mut base = plan(&fixture);
        base.request.tools = vec![definition];
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        assert!(matches!(
            AiProviderCallPlan::new_with_read_capabilities(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                base.correlation_id,
                &subscription_tools,
                &AiToolPolicySet::new(ToolMaturity::ReadOnly),
                &AiGeneratedGraphqlTargetPolicySet::new(),
            ),
            Err(AiError::Forbidden)
        ));

        let (_, query_catalog) = generated_query_catalog();
        let generated_id = query_catalog
            .capabilities()
            .next()
            .expect("one query capability should compile")
            .id()
            .clone();
        let source_id = AiToolId::parse("records.read").expect("static tool ID should parse");
        let source = fixture
            .runtime
            .tool_catalog()
            .descriptor(&source_id)
            .expect("static descriptor should exist");
        let disclosure = fixture
            .runtime
            .tool_catalog()
            .disclosure_schema(&source_id)
            .expect("static disclosure should exist")
            .clone();
        let colliding = AiToolDescriptor::new(
            generated_id.as_str(),
            source.description.clone(),
            AiToolOperationKind::Query,
            source.document.clone(),
            source.argument_schema.clone(),
        )
        .expect("colliding static descriptor should validate")
        .with_result_projection(source.result_projection.clone())
        .with_graphql_contract(
            source
                .graphql_contract
                .clone()
                .expect("static descriptor should bind GraphQL"),
        );
        let mut colliding_catalog = AiToolCatalog::new();
        colliding_catalog
            .register_with_disclosure(STATIC_TOOL_SDL, colliding, disclosure)
            .expect("first colliding kind should register");
        assert!(matches!(
            colliding_catalog.register_query_capability_catalog(&query_catalog),
            Err(AiError::AlreadyExists(id)) if id == generated_id.as_str()
        ));
    }

    #[tokio::test]
    async fn current_resolver_revocation_affects_next_static_and_generated_read() {
        let fixture = fixture(Vec::new()).await;
        let static_id = AiToolId::parse("records.read").expect("tool ID should parse");
        let generated_id = fixture
            .generated_query_id
            .as_ref()
            .expect("generated query should be registered");
        let generated_fingerprint = fixture
            .generated_query_fingerprint
            .as_deref()
            .expect("generated query fingerprint should be retained");

        fixture
            .runtime
            .execute_tool(
                fixture.lease.principal_reference(),
                &static_id,
                static_read_request(&fixture, "static-before-revocation"),
            )
            .await
            .expect("static resolver should initially authorize");
        fixture
            .runtime
            .execute_query_capability(
                fixture.lease.principal_reference(),
                generated_id,
                generated_fingerprint,
                generated_read_plan(),
                generated_read_invocation(&fixture, "generated-before-revocation"),
            )
            .await
            .expect("generated resolver should initially authorize");

        let resolutions_before = fixture.principal_resolutions.load(Ordering::SeqCst);
        fixture.fail_execution.store(true, Ordering::SeqCst);
        assert!(matches!(
            fixture
                .runtime
                .execute_tool(
                    fixture.lease.principal_reference(),
                    &static_id,
                    static_read_request(&fixture, "static-after-revocation"),
                )
                .await,
            Err(AiError::ToolExecutionFailed)
        ));
        assert!(matches!(
            fixture
                .runtime
                .execute_query_capability(
                    fixture.lease.principal_reference(),
                    generated_id,
                    generated_fingerprint,
                    generated_read_plan(),
                    generated_read_invocation(&fixture, "generated-after-revocation"),
                )
                .await,
            Err(AiError::ToolExecutionFailed)
        ));
        assert!(
            fixture.principal_resolutions.load(Ordering::SeqCst) >= resolutions_before + 2,
            "each denied invocation must still resolve current authority"
        );
    }

    fn stateless_tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
        let mut plan = tool_plan(fixture);
        plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
        plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();
        plan
    }

    fn attachment_plan(fixture: &Fixture, bytes: &[u8]) -> AiProviderCallPlan {
        let mut base = plan(fixture);
        let attachment = ModelInputBlock::Attachment {
            attachment_id: Uuid::new_v4().to_string(),
            mime: "image/png".to_owned(),
            byte_count: bytes.len() as u64,
            sha256: hex::encode(sha2::Sha256::digest(bytes)),
        };
        let exact_reference = attachment
            .attachment_egress_reference()
            .expect("attachment source should be canonical");
        base.request.input.push(attachment);
        base.budget.estimate.image_units = 1;
        let estimated_bytes = base.request.conservative_egress_bytes();
        base.transfers[0].attachment_count = 1;
        base.transfers[0].estimated_bytes = estimated_bytes;
        let image_manifest = AiEgressManifest {
            provider_profile_id: "mock-profile".to_owned(),
            provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
            model: base.request.model.clone(),
            destination: "local-mock".to_owned(),
            destination_trust: AiDestinationTrust::Local,
            capability: AiEgressCapability::ImageAnalysis,
            scope: fixture.scope.clone(),
            session_id: Some(fixture.lease.session_id()),
            run_id: Some(fixture.lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "attachment".to_owned(),
                reference: exact_reference,
                classification: DataClassification::Internal,
                trust: AiSourceTrust::UserProvided,
            }],
            estimated_bytes,
            estimated_tokens: 100,
            attachment_count: 1,
            purpose: "test_image_analysis".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "egress-v1".to_owned(),
            consent_reference: None,
        };
        base.transfers.push(image_manifest);
        AiProviderCallPlan::new(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
        )
        .expect("exact attachment provider plan should validate")
    }

    fn supervised_tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
            .expect("supervised tool should be registered");
        let mut policy = AiToolPolicySet::new(ToolMaturity::SupervisedWrite);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let mut base = plan(fixture);
        base.request.tools = vec![ModelToolDefinition {
            tool_id: descriptor.id.as_str().to_owned(),
            provider_name: "records_update".to_owned(),
            fingerprint: descriptor.fingerprint.clone(),
            description: descriptor.description.clone(),
            parameters: descriptor.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        }];
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        AiProviderCallPlan::new_with_supervised_tools(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            &policy,
        )
        .expect("registered enabled supervised tool plan should validate")
    }

    fn consequential_test_service(
        fixture: &Fixture,
    ) -> (OrmAiConsequentialToolCallService, OrmAiApprovalService) {
        let approval_service = OrmAiApprovalService::new(
            fixture.database.clone(),
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowApprovals),
            Arc::new(fixture.runtime.tool_catalog().clone()),
            agql_auth::RecentMfaPolicy {
                maximum_age: Duration::minutes(5),
                clock_skew: Duration::seconds(30),
                allowed_amr: Vec::new(),
                allowed_acr: Vec::new(),
                required_amr: Vec::new(),
                required_context: None,
                match_mode: agql_auth::AssuranceMatchMode::All,
            },
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
        );
        let service = OrmAiConsequentialToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            approval_service.clone(),
            Arc::new(PreviewBuilder),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        (service, approval_service)
    }

    async fn stage_approved_supervised_call(
        fixture: &Fixture,
    ) -> (
        OrmAiConsequentialToolCallService,
        AiRequestedConsequentialToolCall,
    ) {
        let provider_executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let provider_result = provider_executor
            .execute(&fixture.lease, supervised_tool_plan(fixture))
            .await
            .expect("supervised provider call should normalize");
        let (service, approval_service) = consequential_test_service(fixture);
        let context = AiApplicationToolCallContext::new(
            0,
            0,
            fixture.scope.clone(),
            "supervised-recovery-test",
            provider_result.budget_reservation_id().0.to_string(),
        )
        .expect("supervised context should validate");
        let requested = service
            .request_approval(
                &fixture.lease,
                &provider_result,
                context,
                OffsetDateTime::now_utc() + Duration::minutes(5),
                false,
            )
            .await
            .expect("supervised call should park for approval");
        let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: requested.approval_id().0,
                    decision: AiApprovalDecision::Approve,
                    expected_version: pending.row_version,
                },
            )
            .await
            .expect("human approval should persist");
        (service, requested)
    }

    async fn reservation_state(database: &Database<SqliteBackend>) -> String {
        database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let rows = tx
                        .query::<AiBudgetReservationRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if rows.len() != 1 {
                        return Err(OrmPublicError::internal(
                            "expected exactly one budget reservation",
                        ));
                    }
                    Ok(rows.into_iter().next().expect("one row was checked").state)
                })
            })
            .await
            .expect("reservation state should query")
    }

    async fn reservation_count(database: &Database<SqliteBackend>) -> i64 {
        database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiBudgetReservationRecord>()
                        .count()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("reservation count should query")
    }

    #[tokio::test]
    async fn budget_denial_happens_before_transport_and_leaves_no_reservation() {
        let fixture = fixture(Vec::new()).await;
        let policy = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiBudgetPolicyRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("policy query should succeed")
            .into_iter()
            .next()
            .expect("the fixture seeds one budget policy");
        AiBudgetPolicyRecord::update_by_id(
            &fixture.database,
            &policy.id,
            UpdateAiBudgetPolicyRecordInput {
                maximum_input_tokens: Some(Some(10)),
                ..Default::default()
            },
        )
        .await
        .expect("policy ceiling should narrow below the planned estimate");

        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let error = executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .expect_err("an over-ceiling reservation must be denied");

        assert!(matches!(error, AiError::PreTransportBudgetDenied));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_count(&fixture.database).await, 0);
    }

    #[tokio::test]
    async fn only_a_provider_that_stores_responses_feeds_the_stored_response_ledger() {
        // The default plan mode is provider-retained even with
        // `store_responses = false`; that alone must not record a response
        // OpenAI never stored.
        let fixture = fixture(Vec::new()).await;
        let mut result = AiProviderCallResult::test_result(&fixture.lease, None, "resp_1", vec![]);
        assert_eq!(result.provider_kind, ProviderKind::OpenAi);
        assert_eq!(
            result.request_snapshot.continuation_mode,
            ModelContinuationMode::ProviderRetained
        );
        assert_eq!(result.retained_response_profile(), None);
        result.provider_retains_responses = true;
        assert_eq!(
            result.retained_response_profile().as_deref(),
            Some(result.model_inference_manifest.provider_profile_id.as_str())
        );

        // The executor reads the declaration from the provider that sends
        // the request.
        for retains in [false, true] {
            let mock = MockProvider::new(vec![
                ProviderEvent::ResponseStarted {
                    response_id: Some("resp_store_check".to_owned()),
                },
                ProviderEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ProviderEvent::Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some("resp_store_check".to_owned()),
                },
            ])
            .with_capabilities(ProviderCapabilities {
                streaming: true,
                structured_output: true,
                provider_retained_continuation: retains,
                local: true,
                ..ProviderCapabilities::default()
            });
            let fixture = fixture_with_provider(mock).await;
            let executor = AiProviderCallExecutor::new(
                fixture.runtime.clone(),
                fixture.budget_service.clone(),
                fixture.audit.clone(),
                Arc::new(TestUsageAccounting),
                Arc::new(SystemClock),
                AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                    .expect("test provider limits should validate"),
            );
            let result = executor
                .execute(&fixture.lease, plan(&fixture))
                .await
                .expect("provider call should complete");
            assert_eq!(result.provider_retains_responses, retains);
        }
    }

    #[tokio::test]
    async fn post_reservation_budget_binding_denial_releases_before_transport() {
        let fixture = fixture(Vec::new()).await;
        let mut plan = plan(&fixture);
        // The plan was valid when authored, but this adversarial mutation asks
        // the executor to authorize more output than the reservation holds.
        // The executor must release the already-created reservation before it
        // returns the proof-bearing pre-transport denial.
        plan.request.maximum_output_tokens = Some(101);

        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let error = executor
            .execute(&fixture.lease, plan)
            .await
            .expect_err("a reservation that does not authorize the request must be denied");

        assert!(matches!(error, AiError::PreTransportBudgetDenied));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
    }

    #[tokio::test]
    async fn a_gate_opened_for_another_store_cannot_dispatch_this_stores_lease() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("mock-response".to_owned()),
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("mock-response".to_owned()),
            },
        ])
        .await;
        // Reopen the runtime with a live proof minted from a different store.
        let other = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        let other_plan = other
            .schema()
            .plan_migration_to_entities(
                "provider-call-other-store",
                "other AI store",
                AiSchemaModule.entities(),
            )
            .await
            .expect("other AI schema should plan");
        other
            .schema()
            .apply_migration(&other_plan, ApplyOptions::default())
            .await
            .expect("other AI schema should apply");
        let other_proof = crate::orm_runtime_recovery::open_test_epoch(&other).await;
        fixture.runtime.start_gate().close();
        fixture
            .runtime
            .start_gate()
            .open(&other_proof)
            .expect("the other store's proof is valid for its own store");
        assert!(fixture.runtime.start_gate().is_ready());
        assert_ne!(
            fixture.runtime.start_gate().epoch_id(),
            fixture.lease.recovery_epoch_id()
        );

        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        assert!(
            executor
                .execute(&fixture.lease, plan(&fixture))
                .await
                .is_err()
        );
        assert_eq!(fixture.mock.request_count(), 0);
    }

    #[tokio::test]
    async fn successful_mock_turn_audits_egress_and_commits_authoritative_usage() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("mock-response".to_owned()),
            },
            ProviderEvent::TextDelta {
                text: "hello back".to_owned(),
            },
            ProviderEvent::Usage {
                input_tokens: 12,
                output_tokens: 3,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("mock-response".to_owned()),
            },
        ])
        .await;
        let live_sink = Arc::new(OrmAiLiveDeltaService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            Arc::new(SystemClock),
            AiLiveDeltaPersistenceLimits::new(4_096, Duration::seconds(30))
                .expect("test live persistence limits should validate"),
        ));
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        )
        .with_live_delta_sink(
            live_sink,
            AiLiveDeltaCoalescerLimits::new(std::time::Duration::from_millis(50), 4_096)
                .expect("test live coalescer limits should validate"),
        );
        let result = executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .expect("mock provider turn should succeed");
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(result.usage().input_tokens, 12);
        assert_eq!(result.usage().output_tokens, 3);
        assert_eq!(result.usage().cost_microunits, 42);
        assert_eq!(result.cached_input_tokens(), 2);
        assert_eq!(result.provider_response_id(), Some("mock-response"));
        assert_eq!(reservation_state(&fixture.database).await, "committed");

        let live_events = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            event_type: Some(graphql_orm::graphql::filters::StringFilter {
                                eq: Some("provider_live_delta".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(4)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("live events should query");
        assert_eq!(live_events.len(), 1);
        assert_eq!(live_events[0].run_id, Some(fixture.lease.run_id().0));
        assert_eq!(
            live_events[0]
                .protected_payload
                .get("value")
                .and_then(|value| value.get("text"))
                .and_then(serde_json::Value::as_str),
            Some("hello back")
        );
        assert_eq!(
            live_events[0]
                .protected_payload
                .get("value")
                .and_then(|value| value.get("provisional"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        let session_service = OrmAiSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
        );
        let live_page = session_service
            .session_event_page(&fixture.principal, fixture.lease.session_id(), 0, 10)
            .await
            .expect("authorized session window should open live content");
        assert_eq!(live_page.events.len(), 1);
        assert_eq!(live_page.events[0].event_type, "provider_live_delta");
        assert_eq!(
            live_page.events[0]
                .payload
                .0
                .get("text")
                .and_then(serde_json::Value::as_str),
            Some("hello back")
        );

        let audit_count = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiEgressEventRecord>()
                        .count()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("egress audit count should query");
        assert_eq!(audit_count, 1);
        let output_service = OrmAiProviderOutputService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
            AiProviderOutputLimits::new(8, 16, 8, 64 * 1_024, Duration::seconds(30))
                .expect("test output limits should validate"),
        );
        let persisted = output_service
            .persist(&fixture.lease, &result)
            .await
            .expect("provider output should persist through the current fence");
        assert_eq!(
            persisted.block_count(),
            2,
            "text is split into bounded blocks"
        );
        let message = AiMessageRecord::find_by_id(&fixture.database, &persisted.message_id())
            .await
            .expect("assistant message lookup should succeed")
            .expect("assistant message should exist");
        assert_eq!(message.message_role, "assistant");
        assert_eq!(message.block_count, 2);
        assert_eq!(
            message
                .protected_preview
                .as_ref()
                .and_then(|value| value.get("value"))
                .and_then(serde_json::Value::as_str),
            Some("hello ba"),
            "new assistant previews use the canonical protected JSON string",
        );
        let messages = session_service
            .messages(
                &fixture.principal,
                fixture.lease.session_id(),
                KeysetConnectionInput {
                    last: Some(20),
                    ..Default::default()
                }
                .validate(20, 100)
                .expect("provider message page should validate"),
            )
            .await
            .expect("persisted provider output should round-trip through AiMessages");
        assert_eq!(
            messages
                .edges
                .iter()
                .find(|edge| edge.node.id == persisted.message_id())
                .expect("assistant message should be present")
                .node
                .preview,
            "hello ba",
        );
        assert!(matches!(
            fixture
                .run_service
                .finish(
                    &fixture.lease,
                    AiRunCompletion::new(AiRunState::Completed, "stale_completion", None, None,)
                        .expect("stale completion should validate"),
                )
                .await,
            Err(AiError::Conflict)
        ));
        fixture
            .run_service
            .finish(
                persisted.lease(),
                AiRunCompletion::new(
                    AiRunState::Completed,
                    "provider_completed",
                    None,
                    result.provider_response_id().map(str::to_owned),
                )
                .expect("test completion should validate"),
            )
            .await
            .expect("caller can terminally finish after handling the result");
    }

    #[tokio::test]
    async fn completed_stateless_native_item_refusal_commits_usage_and_returns_exact_proof() {
        let fixture = fixture_with_provider(
            MockProvider::new(vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::Usage {
                    input_tokens: 12,
                    output_tokens: 3,
                    cached_input_tokens: 2,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ])
            .with_stateless_native_item_rejection(),
        )
        .await;
        let mut provider_plan = plan(&fixture);
        provider_plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );

        assert!(matches!(
            executor.execute(&fixture.lease, provider_plan).await,
            Err(AiError::StatelessNativeItemRejected)
        ));
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(reservation_state(&fixture.database).await, "committed");
    }

    #[tokio::test]
    async fn stateless_native_item_refusal_with_an_answer_remains_uncertain() {
        let fixture = fixture_with_provider(
            MockProvider::new(vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::TextDelta {
                    text: "an answer that must prevent clean retry".to_owned(),
                },
                ProviderEvent::Usage {
                    input_tokens: 12,
                    output_tokens: 3,
                    cached_input_tokens: 2,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ])
            .with_stateless_native_item_rejection(),
        )
        .await;
        let mut provider_plan = plan(&fixture);
        provider_plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );

        assert!(matches!(
            executor.execute(&fixture.lease, provider_plan).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn provider_failures_emit_only_the_closed_safe_category() {
        let fixture = fixture_with_provider(
            MockProvider::new(Vec::new())
                .with_stream_failure(AiProviderFailureCategory::ProtocolViolation),
        )
        .await;
        let diagnostics = Arc::new(RecordingFailureSink::default());
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        )
        .with_failure_diagnostic_sink(diagnostics.clone());

        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(
            diagnostics
                .0
                .lock()
                .expect("failure diagnostic test lock should remain available")
                .as_slice(),
            &[AiProviderFailureCategory::ProtocolViolation]
        );
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn possible_dispatch_failure_never_releases_the_reservation() {
        for category in [
            AiProviderFailureCategory::ExecutionLimit,
            AiProviderFailureCategory::ProviderRejection,
        ] {
            let fixture =
                fixture_with_provider(MockProvider::new(Vec::new()).with_stream_failure(category))
                    .await;
            let executor = AiProviderCallExecutor::new(
                fixture.runtime.clone(),
                fixture.budget_service.clone(),
                fixture.audit.clone(),
                Arc::new(TestUsageAccounting),
                Arc::new(SystemClock),
                AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
            );
            let error = executor
                .execute(&fixture.lease, plan(&fixture))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                AiError::ProviderFailed | AiError::ProviderExecutionLimit
            ));
            assert_eq!(reservation_state(&fixture.database).await, "uncertain");
        }
    }

    #[tokio::test]
    async fn adapter_rejection_before_dispatch_releases_capacity_and_is_retryable() {
        let fixture = fixture_with_provider(
            MockProvider::new(Vec::new())
                .with_prepare_failure(AiProviderFailureCategory::ProviderRejection),
        )
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );

        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::PreTransportProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
    }

    #[tokio::test]
    async fn executor_marks_only_newly_bound_empty_provider_session_for_initial_turn() {
        let cursor = AiProviderSessionCursor::new("mock.thread", "new-empty-thread")
            .expect("test cursor should validate");
        let mock = MockProvider::new(vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::TextDelta {
                text: "initial retained output".to_owned(),
            },
            ProviderEvent::Usage {
                input_tokens: 8,
                output_tokens: 3,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ])
        .with_provider_session_cursor(cursor);
        let fixture = fixture_with_provider(mock).await;
        let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
            .await
            .expect("session lookup should succeed")
            .expect("session should exist");
        let update = AiSessionRecord::compare_and_swap(
            &fixture.database,
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("session watermark update should succeed");
        assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
        AiMessageRecord::insert(
            &fixture.database,
            CreateAiMessageRecordInput {
                id: fixture.lease.input_message_id(),
                session_id: fixture.lease.session_id().0,
                sequence: 1,
                message_role: "user".to_owned(),
                author_principal_kind: Some("user".to_owned()),
                author_subject: Some(fixture.principal.subject().to_owned()),
                client_message_id: Some(Uuid::new_v4()),
                content_hash: Some("c".repeat(64)),
                run_id: Some(fixture.lease.run_id().0),
                provider_kind: None,
                provider_model: None,
                protected_preview: None,
                block_count: 1,
                completion_state: "complete".to_owned(),
                finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
                content_purged_at: None,
            },
        )
        .await
        .expect("input message should insert");

        let provider_sessions = Arc::new(
            OrmAiProviderSessionService::new(
                fixture.database.clone(),
                Arc::new(AllowAccess),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(SystemClock),
                AiProviderSessionLimits::default(),
                Duration::minutes(5),
            )
            .expect("provider-session service should validate"),
        );
        let descriptor = AiProviderSessionDescriptor::new(
            ProviderKind::OpenAiCompatible,
            "mock-profile",
            "mock-model",
            "a".repeat(64),
            "mock-retained/v1",
            "b".repeat(64),
        )
        .expect("descriptor should validate");
        let session_plan = AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
            .expect("session plan should validate");
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("provider limits should validate"),
        );
        let result = executor
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                plan(&fixture),
                session_plan,
                provider_sessions,
                None,
            )
            .await
            .expect("initial retained provider turn should succeed");
        assert!(result.provider_session_claim().is_some());
        assert_eq!(
            fixture.mock.provider_session_activations(),
            vec![AiProviderSessionActivation::NewlyBoundEmpty]
        );
    }

    #[tokio::test]
    async fn retained_pre_transport_budget_denial_does_not_require_cursor_cleanup() {
        let cursor = AiProviderSessionCursor::new("mock.thread", "budget-denied-empty-thread")
            .expect("test cursor should validate");
        let fixture = fixture_with_provider(
            MockProvider::new(Vec::new()).with_provider_session_cursor(cursor),
        )
        .await;
        let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
            .await
            .expect("session lookup should succeed")
            .expect("session should exist");
        let update = AiSessionRecord::compare_and_swap(
            &fixture.database,
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("session watermark update should succeed");
        assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
        AiMessageRecord::insert(
            &fixture.database,
            CreateAiMessageRecordInput {
                id: fixture.lease.input_message_id(),
                session_id: fixture.lease.session_id().0,
                sequence: 1,
                message_role: "user".to_owned(),
                author_principal_kind: Some("user".to_owned()),
                author_subject: Some(fixture.principal.subject().to_owned()),
                client_message_id: Some(Uuid::new_v4()),
                content_hash: Some("c".repeat(64)),
                run_id: Some(fixture.lease.run_id().0),
                provider_kind: None,
                provider_model: None,
                protected_preview: None,
                block_count: 1,
                completion_state: "complete".to_owned(),
                finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
                content_purged_at: None,
            },
        )
        .await
        .expect("input message should insert");
        let policy = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiBudgetPolicyRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("policy query should succeed")
            .into_iter()
            .next()
            .expect("the fixture seeds one budget policy");
        AiBudgetPolicyRecord::update_by_id(
            &fixture.database,
            &policy.id,
            UpdateAiBudgetPolicyRecordInput {
                maximum_input_tokens: Some(Some(10)),
                ..Default::default()
            },
        )
        .await
        .expect("policy ceiling should narrow below the planned estimate");

        let provider_sessions = Arc::new(
            OrmAiProviderSessionService::new(
                fixture.database.clone(),
                Arc::new(AllowAccess),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(SystemClock),
                AiProviderSessionLimits::default(),
                Duration::minutes(5),
            )
            .expect("provider-session service should validate"),
        );
        let descriptor = AiProviderSessionDescriptor::new(
            ProviderKind::OpenAiCompatible,
            "mock-profile",
            "mock-model",
            "a".repeat(64),
            "mock-retained/v1",
            "b".repeat(64),
        )
        .expect("descriptor should validate");
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("provider limits should validate"),
        );

        let error = executor
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                plan(&fixture),
                AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
                    .expect("session plan should validate"),
                provider_sessions,
                None,
            )
            .await
            .expect_err("the local budget denial must remain certain");

        assert!(matches!(error, AiError::PreTransportBudgetDenied));
        assert_eq!(fixture.mock.request_count(), 0);
        let bindings = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<crate::orm_provider_session::AiProviderSessionBindingRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("provider-session binding query should succeed");
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].state, AiProviderSessionState::Claimed.as_str());
        assert!(bindings[0].cleanup_reason_code.is_none());
    }

    #[tokio::test]
    async fn retained_pre_transport_provider_failure_requires_cleanup_and_defers_safely() {
        let cursor = AiProviderSessionCursor::new("mock.thread", "rejected-empty-thread")
            .expect("test cursor should validate");
        let fixture = fixture_with_provider(
            MockProvider::new(Vec::new())
                .with_provider_session_cursor(cursor)
                .with_prepare_failure(AiProviderFailureCategory::ProviderRejection),
        )
        .await;
        let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
            .await
            .expect("session lookup should succeed")
            .expect("session should exist");
        let update = AiSessionRecord::compare_and_swap(
            &fixture.database,
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("session watermark update should succeed");
        assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
        AiMessageRecord::insert(
            &fixture.database,
            CreateAiMessageRecordInput {
                id: fixture.lease.input_message_id(),
                session_id: fixture.lease.session_id().0,
                sequence: 1,
                message_role: "user".to_owned(),
                author_principal_kind: Some("user".to_owned()),
                author_subject: Some(fixture.principal.subject().to_owned()),
                client_message_id: Some(Uuid::new_v4()),
                content_hash: Some("c".repeat(64)),
                run_id: Some(fixture.lease.run_id().0),
                provider_kind: None,
                provider_model: None,
                protected_preview: None,
                block_count: 1,
                completion_state: "complete".to_owned(),
                finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
                content_purged_at: None,
            },
        )
        .await
        .expect("input message should insert");

        let provider_sessions = Arc::new(
            OrmAiProviderSessionService::new(
                fixture.database.clone(),
                Arc::new(AllowAccess),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(SystemClock),
                AiProviderSessionLimits::default(),
                Duration::minutes(5),
            )
            .expect("provider-session service should validate"),
        );
        let descriptor = AiProviderSessionDescriptor::new(
            ProviderKind::OpenAiCompatible,
            "mock-profile",
            "mock-model",
            "a".repeat(64),
            "mock-retained/v1",
            "b".repeat(64),
        )
        .expect("descriptor should validate");
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("provider limits should validate"),
        );

        let error = executor
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                plan(&fixture),
                AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
                    .expect("session plan should validate"),
                provider_sessions,
                None,
            )
            .await
            .expect_err("a proven pre-transport rejection should defer after cleanup fencing");

        assert!(matches!(error, AiError::ProviderSessionDeferred));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
        let bindings = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<crate::orm_provider_session::AiProviderSessionBindingRecord>()
                        .limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("provider-session binding query should succeed");
        assert_eq!(bindings.len(), 1);
        assert_eq!(
            bindings[0].state,
            AiProviderSessionState::CleanupRequired.as_str()
        );
        assert_eq!(
            bindings[0].cleanup_reason_code.as_deref(),
            Some("provider_session_pre_transport_failure")
        );
    }

    #[tokio::test]
    async fn rebind_fence_loss_discards_the_empty_session_and_defers_safely() {
        let cursor = AiProviderSessionCursor::new("mock.thread", "losing-rebind-thread")
            .expect("test cursor should validate");
        let fixture = fixture_with_provider(
            MockProvider::new(Vec::new()).with_provider_session_cursor(cursor),
        )
        .await;
        let descriptor = AiProviderSessionDescriptor::new(
            ProviderKind::OpenAiCompatible,
            "mock-profile",
            "mock-model",
            "a".repeat(64),
            "mock-retained/v1",
            "b".repeat(64),
        )
        .expect("descriptor should validate");
        let transcript_fingerprint = "d".repeat(64);
        let now = OffsetDateTime::now_utc();
        let authorization = AiProviderSessionRebindAuthorization {
            binding_id: Uuid::new_v4(),
            session_id: fixture.lease.session_id(),
            run_id: fixture.lease.run_id(),
            attempt_id: fixture.lease.attempt_id(),
            run_lease_generation: fixture.lease.lease_generation(),
            binding_row_version: 4,
            binding_claim_generation: 3,
            cleanup_generation: 2,
            provider_absence_observed_at: now,
            expires_at: now + Duration::minutes(1),
            principal_reference: fixture.lease.principal_reference().clone(),
            scope: fixture.scope.clone(),
            descriptor: descriptor.clone(),
            transcript_fingerprint: transcript_fingerprint.clone(),
            static_offering_reset: None,
        };
        let session_service: Arc<dyn AiProviderSessionService> = Arc::new(RejectingRebindService(
            std::sync::Mutex::new(Some(authorization)),
        ));
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("provider limits should validate"),
        );

        assert!(matches!(
            executor
                .execute_with_provider_session(
                    Arc::new(Mutex::new(fixture.lease.clone())),
                    plan(&fixture),
                    AiProviderSessionTurnPlan::new(descriptor, transcript_fingerprint)
                        .expect("session plan should validate"),
                    session_service,
                    None,
                )
                .await,
            Err(AiError::ProviderSessionDeferred)
        ));
        assert_eq!(fixture.mock.discarded_provider_session_count(), 1);
        assert_eq!(fixture.mock.request_count(), 0);
    }

    #[tokio::test]
    async fn completed_builtins_are_counted_but_requested_unused_tools_are_not() {
        let completed_fixture = fixture(vec![
            ProviderEvent::BuiltinToolStarted {
                call_id: "web-call-1".to_owned(),
                kind: "web_search".to_owned(),
            },
            ProviderEvent::BuiltinToolCompleted {
                call_id: "web-call-1".to_owned(),
                result: serde_json::json!({"status": "completed"}),
            },
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("builtin-response".to_owned()),
            },
        ])
        .await;
        let completed_executor = AiProviderCallExecutor::new(
            completed_fixture.runtime.clone(),
            completed_fixture.budget_service.clone(),
            completed_fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate")
                .with_maximum_builtin_tool_calls(2)
                .expect("test tool limit should validate"),
        );
        let completed = completed_executor
            .execute(
                &completed_fixture.lease,
                web_search_plan(&completed_fixture, 2),
            )
            .await
            .expect("exact completed built-in pair should settle");
        assert_eq!(completed.usage().tool_units, 1);
        assert_eq!(completed.builtin_usage().web_search_calls(), 1);
        assert_eq!(completed.builtin_usage().total_calls(), 1);
        assert_eq!(
            reservation_state(&completed_fixture.database).await,
            "committed"
        );

        let unused_fixture = fixture(vec![
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("unused-builtin-response".to_owned()),
            },
        ])
        .await;
        let unused_executor = AiProviderCallExecutor::new(
            unused_fixture.runtime.clone(),
            unused_fixture.budget_service.clone(),
            unused_fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate")
                .with_maximum_builtin_tool_calls(2)
                .expect("test tool limit should validate"),
        );
        let unused = unused_executor
            .execute(&unused_fixture.lease, web_search_plan(&unused_fixture, 2))
            .await
            .expect("unused advertised built-in should not create usage");
        assert_eq!(unused.usage().tool_units, 0);
        assert_eq!(unused.builtin_usage().web_search_calls(), 0);
        assert_eq!(unused.builtin_usage().total_calls(), 0);
        assert_eq!(
            reservation_state(&unused_fixture.database).await,
            "committed"
        );
    }

    #[tokio::test]
    async fn malformed_builtin_completion_keeps_the_reservation_uncertain() {
        let fixture = fixture(vec![
            ProviderEvent::BuiltinToolCompleted {
                call_id: "never-started".to_owned(),
                result: serde_json::json!({"status": "completed"}),
            },
            ProviderEvent::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("malformed-builtin-response".to_owned()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate")
                .with_maximum_builtin_tool_calls(2)
                .expect("test tool limit should validate"),
        );
        assert!(matches!(
            executor
                .execute(&fixture.lease, web_search_plan(&fixture, 2))
                .await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn live_delta_persistence_failure_keeps_provider_usage_uncertain() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("live-failure-response".to_owned()),
            },
            ProviderEvent::TextDelta {
                text: "must persist before delivery".to_owned(),
            },
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("live-failure-response".to_owned()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        )
        .with_live_delta_sink(
            Arc::new(RejectLiveSink),
            AiLiveDeltaCoalescerLimits::default(),
        );

        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::PersistenceFailed)
        ));
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn fragmented_text_retention_preserves_content_and_settles_usage() {
        let fragment = "🙂\n\"";
        let mut events = vec![ProviderEvent::ResponseStarted {
            response_id: Some("fragmented-response".to_owned()),
        }];
        events.extend((0..6_000).map(|_| ProviderEvent::TextDelta {
            text: fragment.to_owned(),
        }));
        events.extend([
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 6_000,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("fragmented-response".to_owned()),
            },
        ]);
        let fixture = fixture(events).await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(4_096, 64 * 1_024, 8 * 1_024 * 1_024).unwrap(),
        );
        let result = executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .unwrap();
        let text: String = result
            .events()
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, fragment.repeat(6_000));
        assert!(result.events().len() < 10);
        assert_eq!(result.usage().output_tokens, 6_000);
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(reservation_state(&fixture.database).await, "committed");
    }

    #[test]
    fn stream_retention_preserves_order_and_serialized_bounds() {
        let limits = AiProviderCallLimits::new(64, 128, 8_192).unwrap();
        let mut events = Vec::new();
        let mut last_bytes = 0;
        let fragment = "🙂\n\"";
        for _ in 0..100 {
            let event = ProviderEvent::TextDelta {
                text: fragment.into(),
            };
            let bytes = serde_json::to_vec(&event).unwrap().len();
            retain_provider_event(&mut events, &mut last_bytes, &event, bytes, limits).unwrap();
            assert_eq!(
                last_bytes,
                serde_json::to_vec(events.last().unwrap()).unwrap().len()
            );
        }
        assert!(events.len() > 1);
        assert!(
            events
                .iter()
                .all(|e| serde_json::to_vec(e).unwrap().len() <= 128)
        );
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, fragment.repeat(100));
        let boundary = events.len();
        for event in [
            ProviderEvent::ReasoningSummaryDelta {
                text: "summary".into(),
            },
            ProviderEvent::ReasoningSummaryDelta {
                text: " continuation".into(),
            },
            ProviderEvent::TextDelta {
                text: "after summary".into(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "one".into(),
                delta: "{".into(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "one".into(),
                delta: "}".into(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "two".into(),
                delta: "{}".into(),
            },
        ] {
            let bytes = serde_json::to_vec(&event).unwrap().len();
            retain_provider_event(&mut events, &mut last_bytes, &event, bytes, limits).unwrap();
        }
        assert_eq!(
            &events[boundary..],
            &[
                ProviderEvent::ReasoningSummaryDelta {
                    text: "summary continuation".into()
                },
                ProviderEvent::TextDelta {
                    text: "after summary".into()
                },
                ProviderEvent::ToolArgumentsDelta {
                    call_id: "one".into(),
                    delta: "{}".into()
                },
                ProviderEvent::ToolArgumentsDelta {
                    call_id: "two".into(),
                    delta: "{}".into()
                },
            ]
        );
        let one_event = AiProviderCallLimits::new(1, 128, 128).unwrap();
        let event = ProviderEvent::ResponseCompleted { response_id: None };
        let bytes = serde_json::to_vec(&event).unwrap().len();
        assert!(
            retain_provider_event(&mut events, &mut last_bytes, &event, bytes, one_event).is_err()
        );
        let event = ProviderEvent::TextDelta {
            text: "x".repeat(129),
        };
        let bytes = serde_json::to_vec(&event).unwrap().len();
        assert!(retain_provider_event(&mut Vec::new(), &mut 0, &event, bytes, limits).is_err());
    }

    #[tokio::test]
    async fn stream_retention_still_enforces_cumulative_incoming_bytes() {
        let fixture = fixture(
            (0..100)
                .map(|_| ProviderEvent::TextDelta { text: "x".into() })
                .collect(),
        )
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 128, 256).unwrap(),
        );
        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn complete_provider_actual_usage_above_estimate_is_committed_in_full() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("actual-over-estimate".into()),
            },
            ProviderEvent::Usage {
                input_tokens: 29390,
                output_tokens: 3000,
                cached_input_tokens: 17152,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("actual-over-estimate".into()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        );
        let result = executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .unwrap();
        assert_eq!(result.usage().input_tokens, 29390);
        assert_eq!(result.usage().output_tokens, 3000);
        assert_eq!(result.cached_input_tokens(), 17152);
        assert_eq!(reservation_state(&fixture.database).await, "committed");
    }
    #[tokio::test]
    async fn metered_incomplete_provider_turn_still_requires_uncertain_recovery() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("metered-incomplete".into()),
            },
            ProviderEvent::Usage {
                input_tokens: 29390,
                output_tokens: 3000,
                cached_input_tokens: 17152,
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        );
        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }
    #[tokio::test]
    async fn incomplete_provider_stream_leaves_budget_uncertain_for_recovery() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("ambiguous-response".to_owned()),
            },
            ProviderEvent::TextDelta {
                text: "partial".to_owned(),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn tool_free_provider_plan_rejects_unoffered_application_tool_event() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("unoffered-tool-response".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "unoffered-call".to_owned(),
                tool_id: "records.read".to_owned(),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );

        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }

    #[tokio::test]
    async fn invalid_plan_binding_fails_before_reservation_or_transport() {
        let fixture = fixture(Vec::new()).await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
        );
        let mut candidate = plan(&fixture);
        candidate.budget.session_id = AiSessionId(Uuid::new_v4());
        assert!(matches!(
            executor.execute(&fixture.lease, candidate).await,
            Err(AiError::PreTransportProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_count(&fixture.database).await, 0);
    }

    #[tokio::test]
    async fn local_preflight_refusals_release_before_reporting_no_dispatch() {
        type ErrorFactory = fn() -> AiError;
        let errors: [(ErrorFactory, &str); 13] = [
            (
                || AiError::InvalidConfiguration("fixture".into()),
                "pre_transport_provider_failed",
            ),
            (
                || AiError::InvalidInput("fixture".into()),
                "pre_transport_provider_failed",
            ),
            (|| AiError::NotFound, "pre_transport_provider_failed"),
            (|| AiError::Conflict, "pre_transport_provider_failed"),
            (|| AiError::Forbidden, "pre_transport_provider_failed"),
            (|| AiError::EgressDenied, "pre_transport_provider_failed"),
            (
                || AiError::ReauthorizationFailed,
                "pre_transport_provider_failed",
            ),
            (|| AiError::RuntimeNotReady, "pre_transport_provider_failed"),
            (
                || AiError::PersistenceFailed,
                "pre_transport_provider_failed",
            ),
            (
                || AiError::PreTransportToolSourceUnavailable,
                "pre_transport_tool_source_unavailable",
            ),
            (|| AiError::BudgetDenied, "pre_transport_budget_denied"),
            (|| AiError::ProviderFailed, "provider_failed"),
            (|| AiError::ToolExecutionFailed, "tool_execution_failed"),
        ];
        for (error, expected) in errors {
            let fixture = fixture(Vec::new()).await;
            let executor = AiProviderCallExecutor::new(
                fixture.runtime.clone(),
                fixture.budget_service.clone(),
                Arc::new(PreflightAuditFailure(error)),
                Arc::new(TestUsageAccounting),
                Arc::new(SystemClock),
                AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
            );
            let result = executor.execute(&fixture.lease, plan(&fixture)).await;
            let returned = result.unwrap_err();
            assert_eq!(
                returned.classification(),
                expected,
                "{}",
                error().classification()
            );
            assert_eq!(fixture.mock.request_count(), 0);
            assert_eq!(reservation_state(&fixture.database).await, "released");
        }
    }

    #[tokio::test]
    async fn failed_egress_audit_prevents_transport_and_releases_capacity() {
        let fixture = fixture(vec![ProviderEvent::Unknown {
            event_type: "must_not_run".to_owned(),
        }])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            Arc::new(FailAudit),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        assert!(matches!(
            executor.execute(&fixture.lease, plan(&fixture)).await,
            Err(AiError::PreTransportProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
    }

    #[tokio::test]
    async fn attachment_plan_without_reopener_fails_before_transport_and_releases_capacity() {
        let fixture = fixture(vec![ProviderEvent::Unknown {
            event_type: "must_not_run".to_owned(),
        }])
        .await;
        let bytes = b"exact-provider-image".to_vec();
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );

        assert!(matches!(
            executor
                .execute(&fixture.lease, attachment_plan(&fixture, &bytes))
                .await,
            Err(AiError::PreTransportProviderFailed)
        ));
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
    }

    #[tokio::test]
    async fn attachment_plan_reopens_exact_bytes_before_uncertain_transport_boundary() {
        let fixture = fixture(vec![
            ProviderEvent::Usage {
                input_tokens: 5,
                output_tokens: 1,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("attachment-response".to_owned()),
            },
        ])
        .await;
        let bytes: Arc<[u8]> = Arc::from(b"exact-provider-image".as_slice());
        let resolver_calls = Arc::new(AtomicUsize::new(0));
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        )
        .with_attachment_resolver(
            Arc::new(ExactAttachmentResolver {
                bytes: bytes.clone(),
                calls: resolver_calls.clone(),
            }),
            AiProviderAttachmentResolutionLimits::default(),
        );

        let result = executor
            .execute(&fixture.lease, attachment_plan(&fixture, &bytes))
            .await
            .expect("exact attachment provider turn should complete");
        assert_eq!(result.provider_response_id(), Some("attachment-response"));
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.mock.request_count(), 1);
        assert_eq!(reservation_state(&fixture.database).await, "committed");
    }

    fn broker_provider_result(
        lease: &AiRunLease,
        previous_response_id: Option<String>,
        response_id: &str,
        call_id: &str,
        definition: &ModelToolDefinition,
        arguments: serde_json::Value,
    ) -> AiProviderCallResult {
        let mut result = AiProviderCallResult::test_result(
            lease,
            previous_response_id,
            response_id,
            vec![(call_id, definition.tool_id.as_str(), arguments)],
        );
        result.request_snapshot.tools = vec![definition.clone()];
        result.tool_calls[0].provider_name = definition.provider_name.clone();
        result.tool_calls[0].tool_fingerprint = definition.fingerprint.clone();
        result
    }

    async fn commit_broker_provider_budget(
        fixture: &Fixture,
        result: AiProviderCallResult,
    ) -> AiProviderCallResult {
        let now = OffsetDateTime::now_utc();
        let reservation = AiBudgetReservationRecord::insert(
            &fixture.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: json!([]),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                tenant_id: fixture.scope.tenant_id.clone(),
                principal_kind: "user".to_owned(),
                principal_subject: fixture.principal.subject().to_owned(),
                session_id: fixture.lease.session_id().0,
                run_id: fixture.lease.run_id().0,
                attempt_id: fixture.lease.attempt_id(),
                lease_generation: fixture.lease.lease_generation(),
                provider_kind: result.provider_kind().as_str().to_owned(),
                provider_model: result.provider_model().to_owned(),
                reasoning_effort: ModelReasoningEffort::Unspecified.as_str().to_owned(),
                pricing_policy_version: "broker-test-pricing-v1".to_owned(),
                reserved_input_tokens: 1,
                reserved_output_tokens: 1,
                reserved_tool_units: 0,
                reserved_image_units: 0,
                reserved_cost_microunits: 1,
                reserved_runs: 1,
                actual_input_tokens: Some(1),
                actual_cached_input_tokens: Some(0),
                actual_output_tokens: Some(1),
                actual_tool_units: Some(0),
                actual_image_units: Some(0),
                actual_cost_microunits: Some(1),
                actual_runs: Some(1),
                idempotency_key: format!(
                    "broker-test-provider-turn-{}",
                    result
                        .provider_response_id()
                        .expect("broker result should have a response ID")
                ),
                state: "committed".to_owned(),
                expires_at: (now + Duration::hours(1)).unix_timestamp(),
                reconciled_at: Some(now.unix_timestamp()),
                settlement_examined_at: 0,
            },
        )
        .await
        .expect("broker test provider budget should commit");
        result.test_with_budget_reservation(AiBudgetReservationId(reservation.id))
    }

    struct BrokerTurnTestHarness<'a> {
        fixture: &'a Fixture,
        checkpoint_service: &'a OrmAiCoordinatorCheckpointService,
        tool_service: &'a OrmAiApplicationToolCallService,
        route: &'a AiToolResultEgressRoute,
        delivery: &'a AiCapabilityDeliveryTurn,
    }

    impl BrokerTurnTestHarness<'_> {
        async fn persist_and_execute(
            &self,
            guard: &mut AiAgentLoopGuard,
            lease: &AiRunLease,
            provider_result: &AiProviderCallResult,
            provider_results: &[&AiProviderCallResult],
        ) -> (AiPersistedApplicationToolCall, AiRunLease) {
            let AiAgentLoopTurn::ToolCalls {
                provider_turn_index,
                call_count,
            } = guard
                .observe_provider_turn(provider_result)
                .expect("broker provider turn should bind to the loop")
            else {
                panic!("broker provider turn must request one tool")
            };
            assert_eq!(call_count, 1);
            let total_tool_calls = usize::try_from(guard.total_tool_calls())
                .expect("bounded tool-call count should fit usize");
            let tool_calls_before_turn = total_tool_calls
                .checked_sub(call_count)
                .expect("observed broker calls should include the current turn");
            let (rules, usage) = test_rule_checkpoint(
                &self.fixture.scope,
                provider_results,
                tool_calls_before_turn,
            );
            let checkpointed_lease = self
                .checkpoint_service
                .persist_provider_turn(
                    lease,
                    provider_result,
                    &self.fixture.scope,
                    "capability-broker-test",
                    self.route,
                    &rules,
                    usage,
                    guard.provider_turns(),
                    guard.total_tool_calls(),
                )
                .await
                .expect("broker provider result should checkpoint");
            let context = AiApplicationToolCallContext::new(
                provider_turn_index,
                0,
                self.fixture.scope.clone(),
                "capability-broker-test",
                provider_result
                    .provider_response_id()
                    .expect("broker response should have an ID"),
            )
            .expect("broker context should validate");
            let persisted = self
                .tool_service
                .execute_capability_broker_call(
                    &checkpointed_lease,
                    provider_result,
                    context,
                    self.route.clone(),
                    self.delivery,
                )
                .await
                .expect("broker call should have one durable outcome");
            guard
                .observe_tool_result(&persisted)
                .expect("durable broker result should bind to the provider call");
            let continuation = guard
                .continuation()
                .expect("one durable broker result should permit continuation");
            let original = continuation.checkpoint_value();
            let continuation = match continuation.task_context_state().unwrap() {
                crate::AiAgentContinuationTaskContextState::Ordinary => continuation,
                _ => panic!("ordinary broker continuation must not prepare native task context"),
            };
            assert_eq!(continuation.checkpoint_value(), original);
            let total_tool_calls = usize::try_from(guard.total_tool_calls())
                .expect("bounded tool-call count should fit usize");
            let (_, usage) =
                test_rule_checkpoint(&self.fixture.scope, provider_results, total_tool_calls);
            let batch_lease = self
                .checkpoint_service
                .persist_tool_batch(
                    persisted.lease(),
                    provider_result,
                    std::slice::from_ref(&persisted),
                    &continuation,
                    &self.fixture.scope,
                    "capability-broker-test",
                    self.route,
                    &rules,
                    usage,
                    guard.provider_turns(),
                    guard.total_tool_calls(),
                )
                .await
                .expect("broker tool batch should checkpoint");
            let adopted = self
                .checkpoint_service
                .adopt_tool_batch(&batch_lease)
                .await
                .expect("broker tool batch should reauthorize")
                .expect("broker tool batch should remain adoptable");
            let ready_lease = self
                .checkpoint_service
                .consume_before_provider(&batch_lease, adopted.checkpoint_id())
                .await
                .expect("broker checkpoint should consume exactly once");
            (persisted, ready_lease)
        }
    }

    fn broker_output(call: &AiPersistedApplicationToolCall) -> &serde_json::Value {
        match call
            .model_input()
            .expect("broker result should be model-visible")
        {
            ModelInputBlock::ToolResult { output, .. } => output,
            _ => panic!("broker result must be a tool result"),
        }
    }

    #[tokio::test]
    async fn fixed_broker_round_trip_is_durable_and_executes_through_the_ordinary_resolver() {
        fixed_broker_round_trip(GENERATED_QUERY_SDL).await;
    }

    #[tokio::test]
    async fn fixed_broker_refuses_to_send_discovery_from_a_stale_typed_index() {
        let stale_sdl =
            GENERATED_QUERY_SDL.replace("subject: String!", "subject: String!, version: Int");
        fixed_broker_round_trip(&stale_sdl).await;
    }

    async fn fixed_broker_round_trip(index_sdl: &str) {
        let fixture = fixture(Vec::new()).await;
        let (semantics, query_catalog) = generated_query_catalog_for_sdl(index_sdl);
        let capability_index = Arc::new(
            AiCapabilityIndex::compile(
                GraphqlExecutionTargetId::parse("generated-read-application")
                    .expect("generated target should validate"),
                query_catalog.finished_schema_fingerprint(),
                &semantics,
                Some(&query_catalog),
                None,
                None,
                [],
                "target-policy-v1",
                AiCapabilityIndexLimits::default(),
            )
            .expect("generated capability index should compile"),
        );
        let generated_id = fixture
            .generated_query_id
            .as_ref()
            .expect("fixture should register the generated query");
        let generated_definition = fixture
            .runtime
            .tool_catalog()
            .query_capability_model_definition(
                generated_id,
                capability_provider_alias(generated_id),
            )
            .expect("registered generated query should project");
        let broker = Arc::new(
            AiCapabilityDiscoveryBroker::new(
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(BrokerCurrentIndex(Arc::clone(&capability_index))),
                Arc::new(BrokerAuthority {
                    allowed: AtomicBool::new(true),
                    policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
                }),
                Arc::new(SystemClock),
                Duration::seconds(30),
            )
            .expect("capability broker should validate"),
        );
        let capability_index_set = AiCapabilityIndexSet::compile([Arc::clone(&capability_index)])
            .expect("capability index set should compile");
        let binding = AiProviderCapabilitySessionBinding::new(
            AiCapabilityDeliveryMode::FixedBroker,
            capability_index_set.fingerprint(),
            BTreeSet::new(),
            "test-provider-projection-v1",
            "coordinator-test-model",
            ModelReasoningEffort::Unspecified,
            "f".repeat(64),
        )
        .expect("provider capability binding should validate");
        let capabilities = ProviderCapabilities {
            custom_tools: true,
            capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
            ..ProviderCapabilities::default()
        };
        let delivery = AiCapabilityDeliveryTurn::select(
            &capabilities,
            capability_index_set.fingerprint(),
            vec![generated_definition],
            true,
            binding,
            broker,
            AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
                .expect("broker session should validate"),
        )
        .expect("fixed broker delivery should select");
        let definitions = delivery.current_tools();
        let discover_definition = definitions
            .iter()
            .find(|definition| definition.tool_id == AI_CAPABILITY_DISCOVER_TOOL_ID)
            .expect("fixed broker should offer discovery");
        let describe_definition = definitions
            .iter()
            .find(|definition| definition.tool_id == AI_CAPABILITY_DESCRIBE_TOOL_ID)
            .expect("fixed broker should offer describe");
        let execute_definition = definitions
            .iter()
            .find(|definition| definition.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
            .expect("fixed broker should offer execute");
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_capability_broker_result",
            "none",
            "egress-v1",
        )
        .expect("broker result route should validate");
        let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        );
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                16_384,
                256 * 1_024,
                8,
                8,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("tool limits should validate"),
        );
        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(8, 8).expect("broker loop limits should validate"),
        );
        let broker_turns = BrokerTurnTestHarness {
            fixture: &fixture,
            checkpoint_service: &checkpoint_service,
            tool_service: &tool_service,
            route: &route,
            delivery: &delivery,
        };

        let discover = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &fixture.lease,
                None,
                "broker-response-1",
                "broker-discover-call",
                discover_definition,
                json!({
                    "text": "reviewed generated record",
                    "namespace": "generated-read",
                    "kind": "generated_query",
                    "entityOrClass": null,
                    "maximumResults": 1
                }),
            ),
        )
        .await;
        let (discover_call, lease) = broker_turns
            .persist_and_execute(&mut guard, &fixture.lease, &discover, &[&discover])
            .await;
        if index_sdl != GENERATED_QUERY_SDL {
            let output = broker_output(&discover_call);
            assert_eq!(output["code"], "capability_stale");
            assert!(output.get("candidates").is_none());
            assert!(output.get("signature").is_none());
            assert!(output.get("signatures").is_none());
            // Seed a genuine run-bound loaded reference into the delivery
            // session via the unbound broker so the execute step exercises
            // the runtime-bound broker guard rather than unknown-reference
            // rejection.
            let stale_run = crate::AiCapabilityRunBinding::from_lease(
                &lease,
                discover.provider_kind().clone(),
                delivery.session_binding(),
            );
            let unbound_discover = delivery
                .broker()
                .dispatch_discover(
                    lease.principal_reference(),
                    &stale_run,
                    delivery.session(),
                    &json!({
                        "text": "reviewed generated record",
                        "namespace": "generated-read",
                        "kind": "generated_query",
                        "entityOrClass": null,
                        "maximumResults": 1
                    }),
                )
                .await
                .expect("unbound broker issues candidate from stale index");
            let candidate = &unbound_discover["candidates"][0];
            let unbound_describe = delivery
                .broker()
                .dispatch_describe(
                    lease.principal_reference(),
                    &stale_run,
                    delivery.session(),
                    &json!({
                        "capabilityId": candidate["capabilityId"],
                        "candidateReference": candidate["candidateReference"]
                    }),
                )
                .await
                .expect("unbound broker issues a genuine loaded reference");
            let real_loaded_reference = unbound_describe.loaded_reference().to_owned();
            let execute = commit_broker_provider_budget(
                &fixture,
                broker_provider_result(
                    &lease,
                    Some("broker-response-1".to_owned()),
                    "broker-response-2",
                    "broker-execute-call",
                    execute_definition,
                    json!({
                        "loadedReference": real_loaded_reference,
                        "arguments": [{"name": "recordId", "value": "record-42"}],
                        "selections": ["recordId", "subject"],
                        "relationshipArguments": [],
                        "relationshipMaximumItems": [],
                        "maximumItems": null
                    }),
                ),
            )
            .await;
            let (execute_call, _lease) = broker_turns
                .persist_and_execute(&mut guard, &lease, &execute, &[&discover, &execute])
                .await;
            let execute_output = broker_output(&execute_call);
            assert!(execute_output.get("data").is_none());
            assert_eq!(execute_output["code"], "selection_stale");
            assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
            return;
        }
        let candidate = &broker_output(&discover_call)["candidates"][0];
        // Broker version 2 discovers the entity; its one operation is the
        // registered generated root, which execute resolves without naming.
        assert_eq!(candidate["kind"], "generated_entity");
        assert_eq!(
            capability_index
                .entity_entry_of(generated_id)
                .map(|entity| entity.id.as_str()),
            candidate["capabilityId"].as_str()
        );
        assert_eq!(candidate["operations"].as_array().map(Vec::len), Some(1));

        let describe = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("broker-response-1".to_owned()),
                "broker-response-2",
                "broker-describe-call",
                describe_definition,
                json!({
                    "capabilityId": candidate["capabilityId"],
                    "candidateReference": candidate["candidateReference"]
                }),
            ),
        )
        .await;
        let (describe_call, lease) = broker_turns
            .persist_and_execute(&mut guard, &lease, &describe, &[&discover, &describe])
            .await;
        let loaded_reference = broker_output(&describe_call)["loadedReference"]
            .as_str()
            .expect("description should carry an opaque loaded reference")
            .to_owned();

        // A model-added bound for an unsupported relationship must fail
        // before execution, persist a content-free correction, and permit a
        // fresh corrected call through the same checkpoint/egress path.
        let invalid = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("broker-response-2".to_owned()),
                "broker-response-invalid",
                "broker-invalid-call",
                execute_definition,
                json!({
                    "loadedReference": loaded_reference,
                    "arguments": [{"name": "recordId", "value": "record-42"}],
                    "selections": ["recordId", "subject"],
                    "relationshipArguments": [],
                    "relationshipMaximumItems": [{"path": "sensitive_model_value", "maximumItems": 10}],
                    "maximumItems": null
                }),
            ),
        ).await;
        let (invalid_call, lease) = broker_turns
            .persist_and_execute(
                &mut guard,
                &lease,
                &invalid,
                &[&discover, &describe, &invalid],
            )
            .await;
        let correction = broker_output(&invalid_call);
        assert_eq!(correction["code"], "invalid_arguments");
        assert_eq!(correction["version"], 2);
        assert!(
            correction["correction"]
                .as_str()
                .unwrap()
                .contains("send relationshipMaximumItems as an empty array")
        );
        assert!(!correction.to_string().contains("sensitive_model_value"));
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);

        let execute = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("broker-response-invalid".to_owned()),
                "broker-response-3",
                "broker-execute-call",
                execute_definition,
                json!({
                    "loadedReference": loaded_reference,
                    "arguments": [{"name": "recordId", "value": "record-42"}],
                    "selections": ["recordId", "subject"],
                    "relationshipArguments": [],
                    "relationshipMaximumItems": [],
                    "maximumItems": null
                }),
            ),
        )
        .await;
        let (execute_call, _lease) = broker_turns
            .persist_and_execute(
                &mut guard,
                &lease,
                &execute,
                &[&discover, &describe, &invalid, &execute],
            )
            .await;
        let execute_output = broker_output(&execute_call);
        assert_eq!(
            execute_output["data"]["GeneratedRecord"]["recordId"], "record-42",
            "unexpected broker execute output: {execute_output}"
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        let amplification = delivery.amplification();
        assert_eq!(amplification.discover_calls, 1);
        assert_eq!(amplification.describe_calls, 1);
        assert_eq!(amplification.execute_calls, 2);
        assert_eq!(amplification.total_calls(), 4);

        let rows = AiToolCallRecord::query(fixture.database.pool())
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(fixture.lease.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(10)
            .fetch_all()
            .await
            .expect("broker tool rows should load");
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter().filter(|row| row.state == "completed").count(),
            3
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row.state == "execution_failed"
                    && row.authorization_code.as_deref() == Some("invalid_arguments"))
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .map(|row| row.tool_id.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                AI_CAPABILITY_DISCOVER_TOOL_ID,
                AI_CAPABILITY_DESCRIBE_TOOL_ID,
                AI_CAPABILITY_EXECUTE_TOOL_ID,
            ])
        );
    }

    #[tokio::test]
    async fn fixed_broker_runs_a_brokered_static_read_tool_through_ordinary_tool_authorization() {
        let fixture = fixture(Vec::new()).await;
        let static_id = AiToolId::parse("records.read").expect("static tool ID");
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&static_id)
            .expect("fixture should register the static read tool")
            .clone();
        let semantics = GraphqlSemanticCatalog::compose(
            Vec::new(),
            &GraphqlOperationCatalog::compose(std::iter::empty()),
        )
        .expect("empty semantic catalogue should validate");
        let capability_index = Arc::new(
            AiCapabilityIndex::compile(
                GraphqlExecutionTargetId::parse("local-application")
                    .expect("static target should validate"),
                crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
                &semantics,
                None,
                None,
                None,
                [descriptor.clone()],
                "target-policy-v1",
                AiCapabilityIndexLimits::default(),
            )
            .expect("static capability index should compile"),
        );
        let broker = Arc::new(
            AiCapabilityDiscoveryBroker::new(
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(BrokerCurrentIndex(Arc::clone(&capability_index))),
                Arc::new(BrokerAuthority {
                    allowed: AtomicBool::new(true),
                    policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
                }),
                Arc::new(SystemClock),
                Duration::seconds(30),
            )
            .expect("capability broker should validate"),
        );
        let capability_index_set = AiCapabilityIndexSet::compile([Arc::clone(&capability_index)])
            .expect("capability index set should compile");
        let capabilities = ProviderCapabilities {
            custom_tools: true,
            capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
            ..ProviderCapabilities::default()
        };
        // The static tool is not a bootstrap definition: the surface is the
        // four broker definitions only, and the session binding is the one a
        // run with no static tool at all would have.
        let select = |session: AiCapabilityBrokerSession| {
            AiCapabilityDeliveryTurn::select(
                &capabilities,
                capability_index_set.fingerprint(),
                Vec::new(),
                true,
                AiProviderCapabilitySessionBinding::new(
                    AiCapabilityDeliveryMode::FixedBroker,
                    capability_index_set.fingerprint(),
                    BTreeSet::new(),
                    "test-provider-projection-v1",
                    "coordinator-test-model",
                    ModelReasoningEffort::Unspecified,
                    "f".repeat(64),
                )
                .expect("provider capability binding should validate"),
                Arc::clone(&broker),
                session,
            )
            .expect("fixed broker delivery should select")
        };
        let unbrokered = select(
            AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
                .expect("broker session should validate"),
        );
        let delivery = select(
            AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
                .expect("broker session should validate")
                .with_brokered_static_tools(BTreeSet::from([descriptor.fingerprint.clone()]))
                .expect("brokered static tools should validate"),
        );
        assert_eq!(delivery.current_tools(), unbrokered.current_tools());
        assert_eq!(delivery.current_tools().len(), 5);
        assert_eq!(
            delivery.session_binding().fingerprint(),
            unbrokered.session_binding().fingerprint()
        );

        // Hierarchical rules apply to a brokered static tool exactly as they
        // apply to an offered one.
        let rules = test_rules(fixture.scope.clone());
        assert!(crate::orm_coordinator::brokered_static_tools_follow_rules(
            &delivery, &rules
        ));
        let restricted = AiResolvedRuleSet::new(
            fixture.scope.clone(),
            AiRuleConstraints {
                allowed_tool_fingerprints: Some(
                    delivery
                        .current_tools()
                        .iter()
                        .map(|definition| definition.fingerprint.clone())
                        .collect(),
                ),
                ..rules.constraints().clone()
            },
            rules.applied_layers().to_vec(),
        )
        .expect("restricted rules should validate");
        assert!(!crate::orm_coordinator::brokered_static_tools_follow_rules(
            &delivery,
            &restricted
        ));
        assert!(crate::orm_coordinator::brokered_static_tools_follow_rules(
            &unbrokered,
            &restricted
        ));

        let definitions = delivery.current_tools();
        let definition = |tool_id: &str| {
            definitions
                .iter()
                .find(|definition| definition.tool_id == tool_id)
                .expect("fixed broker should offer the operation")
        };
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_capability_broker_result",
            "none",
            "egress-v1",
        )
        .expect("broker result route should validate");
        let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        );
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                16_384,
                256 * 1_024,
                8,
                8,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("tool limits should validate"),
        );
        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(8, 8).expect("broker loop limits should validate"),
        );
        let broker_turns = BrokerTurnTestHarness {
            fixture: &fixture,
            checkpoint_service: &checkpoint_service,
            tool_service: &tool_service,
            route: &route,
            delivery: &delivery,
        };

        let discover = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &fixture.lease,
                None,
                "static-broker-response-1",
                "static-broker-discover-call",
                definition(AI_CAPABILITY_DISCOVER_TOOL_ID),
                json!({
                    "text": "read one authorized record",
                    "namespace": null,
                    "kind": null,
                    "entityOrClass": null,
                    "maximumResults": 4
                }),
            ),
        )
        .await;
        let (discover_call, lease) = broker_turns
            .persist_and_execute(&mut guard, &fixture.lease, &discover, &[&discover])
            .await;
        let candidate = &broker_output(&discover_call)["candidates"][0];
        assert_eq!(candidate["capabilityId"], "records.read");
        assert_eq!(candidate["kind"], "reviewed_static");

        let describe = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("static-broker-response-1".to_owned()),
                "static-broker-response-2",
                "static-broker-describe-call",
                definition(AI_CAPABILITY_DESCRIBE_TOOL_ID),
                json!({
                    "capabilityId": candidate["capabilityId"],
                    "candidateReference": candidate["candidateReference"]
                }),
            ),
        )
        .await;
        let (describe_call, lease) = broker_turns
            .persist_and_execute(&mut guard, &lease, &describe, &[&discover, &describe])
            .await;
        let description = broker_output(&describe_call);
        // Describe carries the review metadata and a signature of the
        // reviewed argument schema of the exact registered tool, whose
        // result is fixed.
        assert_eq!(description["kind"], "reviewed_static");
        assert_eq!(description["risk"], json!(descriptor.risk));
        assert_eq!(description["approval"], json!(descriptor.approval));
        assert_eq!(description["version"], 3);
        let operations = description["operations"].as_array().expect("operations");
        assert_eq!(operations.len(), 1);
        let signature = operations[0]["signature"].as_str().expect("signature");
        assert!(signature.ends_with("-> fixed"), "{signature}");
        assert!(description.get("planSchema").is_none());
        let loaded_reference = description["loadedReference"]
            .as_str()
            .expect("description should carry an opaque loaded reference")
            .to_owned();

        // Arguments the registered schema refuses never reach the resolver.
        let invalid = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("static-broker-response-2".to_owned()),
                "static-broker-response-invalid",
                "static-broker-invalid-call",
                definition(AI_CAPABILITY_EXECUTE_TOOL_ID),
                json!({
                    "loadedReference": loaded_reference,
                    "arguments": [{"name": "unreviewed", "value": "record-7"}],
                    "selections": []
                }),
            ),
        )
        .await;
        let (invalid_call, lease) = broker_turns
            .persist_and_execute(
                &mut guard,
                &lease,
                &invalid,
                &[&discover, &describe, &invalid],
            )
            .await;
        assert_eq!(broker_output(&invalid_call)["code"], "invalid_arguments");
        assert_eq!(
            invalid_call.state(),
            AiApplicationToolCallState::ExecutionFailed
        );

        let execute = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("static-broker-response-invalid".to_owned()),
                "static-broker-response-3",
                "static-broker-execute-call",
                definition(AI_CAPABILITY_EXECUTE_TOOL_ID),
                json!({
                    "loadedReference": loaded_reference,
                    "arguments": [{"name": "recordId", "value": "record-7"}],
                    "selections": []
                }),
            ),
        )
        .await;
        let (execute_call, _lease) = broker_turns
            .persist_and_execute(
                &mut guard,
                &lease,
                &execute,
                &[&discover, &describe, &invalid, &execute],
            )
            .await;
        assert_eq!(execute_call.state(), AiApplicationToolCallState::Completed);
        assert!(
            broker_output(&execute_call)
                .to_string()
                .contains("record-7"),
            "unexpected brokered static output: {}",
            broker_output(&execute_call)
        );

        let rows = AiToolCallRecord::query(fixture.database.pool())
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(fixture.lease.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(10)
            .fetch_all()
            .await
            .expect("broker tool rows should load");
        // Every row is a broker call; the static tool never became a
        // provider definition.
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|row| {
            [
                AI_CAPABILITY_DISCOVER_TOOL_ID,
                AI_CAPABILITY_DESCRIBE_TOOL_ID,
                AI_CAPABILITY_EXECUTE_TOOL_ID,
            ]
            .contains(&row.tool_id.as_str())
        }));
        let executed = rows
            .iter()
            .find(|row| row.state == "completed" && row.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
            .expect("completed brokered static row");
        // The stored result is bound to the static tool's own reviewed
        // disclosure schema.
        assert_eq!(
            executed.disclosure_schema_fingerprint.as_deref(),
            fixture
                .runtime
                .tool_catalog()
                .disclosure_schema(&static_id)
                .map(crate::AiDisclosureSchema::fingerprint)
        );
    }

    #[tokio::test]
    async fn mixed_static_and_generated_reads_execute_through_one_fresh_principal_path() {
        let (_, generated_catalog) = generated_query_catalog();
        let generated_id = generated_catalog
            .capabilities()
            .next()
            .expect("one generated query should compile")
            .id()
            .as_str()
            .to_owned();
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("mixed-read-response".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "static-call".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "static-call".to_owned(),
                arguments: json!({"recordId": "static-1"}),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "generated-call".to_owned(),
                tool_id: generated_id,
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "generated-call".to_owned(),
                arguments: json!({
                    "arguments": {"recordId": "generated-1"},
                    "selections": ["recordId", "subject"],
                    "relationshipArguments": {},
                    "relationshipMaximumItems": {}
                }),
            },
            ProviderEvent::Usage {
                input_tokens: 18,
                output_tokens: 7,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("mixed-read-response".to_owned()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let provider_result = executor
            .execute(&fixture.lease, mixed_read_plan(&fixture))
            .await
            .expect("one mixed provider turn should validate");
        assert_eq!(provider_result.tool_calls().len(), 2);

        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_mixed_read_results",
            "none",
            "egress-v1",
        )
        .expect("test mixed result route should validate");
        let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        );
        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
        );
        guard
            .observe_provider_turn(&provider_result)
            .expect("mixed provider turn should bind to the loop guard");
        let (rules, usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
        let mut current_lease = checkpoint_service
            .persist_provider_turn(
                &fixture.lease,
                &provider_result,
                &fixture.scope,
                "mixed-read-test",
                &route,
                &rules,
                usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("mixed provider result should checkpoint");
        let resolutions_before = fixture.principal_resolutions.load(Ordering::SeqCst);
        let service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        let mut persisted = Vec::new();
        for tool_call_index in 0..2 {
            let context = AiApplicationToolCallContext::new(
                0,
                tool_call_index,
                fixture.scope.clone(),
                "mixed-read-test",
                "mixed-read-response",
            )
            .expect("mixed tool context should validate");
            let call = service
                .execute_read_only(&current_lease, &provider_result, context, route.clone())
                .await
                .expect("each mixed read should use the ordinary durable service");
            current_lease = call.lease().clone();
            persisted.push(call);
        }
        assert!(persisted.iter().all(|call| {
            call.state() == AiApplicationToolCallState::Completed && call.model_input().is_some()
        }));
        assert_eq!(
            persisted
                .iter()
                .map(AiPersistedApplicationToolCall::provider_call_id)
                .collect::<Vec<_>>(),
            vec!["static-call", "generated-call"]
        );
        assert!(
            fixture.principal_resolutions.load(Ordering::SeqCst) >= resolutions_before + 4,
            "each invocation must rehydrate before and after ordinary resolver execution"
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn extended_tool_limits_are_admitted_by_stream_and_durable_executor() {
        for limit in [256, 1_024] {
            assert!(
                AiProviderCallLimits::new(4_096, 65_536, 8_388_608)
                    .unwrap()
                    .with_maximum_tool_calls(limit)
                    .is_ok()
            );
            assert!(
                crate::AiApplicationToolCallLimits::new(
                    65_536,
                    16_777_216,
                    256,
                    limit,
                    Duration::seconds(60),
                    Duration::seconds(60)
                )
                .is_ok()
            );
        }
        assert!(
            AiProviderCallLimits::new(1, 1, 1)
                .unwrap()
                .with_maximum_tool_calls(1_025)
                .is_err()
        );
        assert!(
            crate::AiApplicationToolCallLimits::new(
                1,
                1,
                256,
                1_025,
                Duration::seconds(1),
                Duration::seconds(1)
            )
            .is_err()
        );
    }

    struct NativeTestRuleResolver;

    fn native_test_rules(scope: AiScope) -> AiResolvedRuleSet {
        let rules = test_rules(scope.clone());
        let mut constraints = rules.constraints().clone();
        constraints.maximum_tool_maturity = ToolMaturity::AutonomousWrite;
        AiResolvedRuleSet::new(scope, constraints, rules.applied_layers().to_vec()).unwrap()
    }

    #[async_trait]
    impl AiAgentRuleResolver for NativeTestRuleResolver {
        async fn resolve_rules(
            &self,
            _lease: &AiRunLease,
            scope: &AiScope,
        ) -> Result<AiAgentRuleResolution, AiError> {
            AiAgentRuleResolution::new(native_test_rules(scope.clone()), OffsetDateTime::now_utc())
        }
    }

    struct NativeOutcomeFailureProtector(Arc<AtomicBool>);

    #[async_trait]
    impl crate::AiContentProtector for NativeOutcomeFailureProtector {
        async fn protect(
            &self,
            policy: &AiContentProtectionPolicy,
            context: &crate::ContentProtectionContext,
            value: serde_json::Value,
        ) -> Result<crate::ProtectedContentEnvelope, crate::ContentProtectionError> {
            if self.0.load(Ordering::SeqCst)
                && context.entity == "graphql_orm_ai_run_checkpoints"
                && value.get("checkpointKind") == Some(&json!("native_approved_outcome_persisted"))
            {
                return Err(crate::ContentProtectionError::ValidationFailed);
            }
            crate::AiContentProtector::protect(
                &DatabaseManagedContentProtector,
                policy,
                context,
                value,
            )
            .await
        }
        async fn open(
            &self,
            policy: &AiContentProtectionPolicy,
            context: &crate::ContentProtectionContext,
            envelope: &crate::ProtectedContentEnvelope,
        ) -> Result<serde_json::Value, crate::ContentProtectionError> {
            crate::AiContentProtector::open(
                &DatabaseManagedContentProtector,
                policy,
                context,
                envelope,
            )
            .await
        }
    }

    #[tokio::test]
    async fn native_prepared_receipt_blocks_later_writes_but_allows_read_and_exact_accounting() {
        native_approval_lifecycle(false, false, NativeRecovery::Adopt).await;
    }

    #[tokio::test]
    async fn native_outcome_graph_defect_quarantines_but_a_refused_read_skips() {
        native_approval_lifecycle(false, false, NativeRecovery::CorruptGraph).await;
        native_approval_lifecycle(false, false, NativeRecovery::RefusedRead).await;
    }

    #[tokio::test]
    async fn a_partially_filtered_native_cohort_skips_but_a_missing_call_quarantines() {
        // Call index 0 is an earlier automatic call of the same turn.
        native_approval_lifecycle(false, true, NativeRecovery::HiddenFirstCall).await;
        native_approval_lifecycle(false, true, NativeRecovery::MissingFirstCall).await;
    }

    #[tokio::test]
    async fn approved_claim_still_expires_an_unverifiable_native_approval_and_continues() {
        native_approval_lifecycle(false, true, NativeRecovery::ClaimWithHiddenFirstCall).await;
    }

    #[tokio::test]
    async fn native_approved_effect_without_outcome_checkpoint_stays_recovery_required() {
        native_approval_lifecycle(true, true, NativeRecovery::Adopt).await;
    }

    #[tokio::test]
    async fn native_approval_resume_preserves_earlier_automatic_effect_without_replay() {
        native_approval_lifecycle(false, true, NativeRecovery::Adopt).await;
    }

    /// What happens to the native outcome checkpoint after it is written.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum NativeRecovery {
        /// Adopt it on a replacement attempt.
        Adopt,
        /// Expire the lease after corrupting a persisted graph fact.
        CorruptGraph,
        /// Expire the lease and recover through a handle that refuses to read
        /// the native candidate.
        RefusedRead,
        /// Expire the lease and recover under a row policy that hides tool
        /// call index 0 of the native cohort.
        HiddenFirstCall,
        /// Expire the lease after deleting tool call index 0, with no row
        /// policy or backend row security.
        MissingFirstCall,
        /// Claim the approved wait under a row policy that hides tool call
        /// index 0, before any recovery.
        ClaimWithHiddenFirstCall,
    }

    /// Hides tool call index 0 from every read.
    struct HideFirstToolCall;

    impl graphql_orm::graphql::orm::RowPolicy<crate::AiOrmBackend> for HideFirstToolCall {
        fn can_read_row<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database<crate::AiOrmBackend>,
            _entity_name: &'static str,
            _policy_key: Option<&'static str>,
            _surface: graphql_orm::graphql::orm::EntityAccessSurface,
            row: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let visible = row
                .downcast_ref::<AiToolCallRecord>()
                .is_none_or(|call| call.tool_call_index != 0);
            Box::pin(async move { Ok(visible) })
        }

        fn can_write_row<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database<crate::AiOrmBackend>,
            _entity_name: &'static str,
            _policy_key: Option<&'static str>,
            _surface: graphql_orm::graphql::orm::EntityAccessSurface,
            _row: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    /// Refuses repository reads of native approval candidates.
    #[derive(Clone)]
    struct RefuseCandidateReads;

    impl graphql_orm::graphql::orm::EntityPolicy<crate::AiOrmBackend> for RefuseCandidateReads {
        fn can_access_entity<'a>(
            &'a self,
            _context: Option<&'a async_graphql::Context<'_>>,
            _database: &'a Database<crate::AiOrmBackend>,
            entity_name: &'static str,
            _policy_key: Option<&'static str>,
            kind: graphql_orm::graphql::orm::EntityAccessKind,
            surface: graphql_orm::graphql::orm::EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let allowed = surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository
                && !(entity_name == "AiNativeApprovalCandidateRecord"
                    && kind == graphql_orm::graphql::orm::EntityAccessKind::Read);
            Box::pin(async move { Ok(allowed) })
        }
    }

    async fn native_approval_lifecycle(
        fail_outcome: bool,
        earlier_automatic: bool,
        recovery: NativeRecovery,
    ) {
        let pending_index = usize::from(earlier_automatic);
        let call_count = u32::try_from(3 + pending_index).unwrap();
        let outcome_failure = Arc::new(AtomicBool::new(false));
        let fixture = static_automatic_fixture().await;
        let base = plan(&fixture);
        let current = fixture
            .runtime
            .resolve_current_principal(fixture.lease.principal_reference())
            .await
            .unwrap();
        let budget = fixture
            .budget_service
            .reserve(&current, base.budget.clone())
            .await
            .unwrap();
        fixture
            .budget_service
            .reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: budget.id(),
                    attempt_id: fixture.lease.attempt_id(),
                    lease_generation: fixture.lease.lease_generation(),
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                },
            )
            .await
            .unwrap();
        let sessions = Arc::new(
            OrmAiProviderSessionService::new(
                fixture.database.clone(),
                Arc::new(AllowAccess),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(SystemClock),
                AiProviderSessionLimits::default(),
                Duration::minutes(5),
            )
            .unwrap(),
        );
        let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
            .await
            .unwrap()
            .unwrap();
        AiSessionRecord::compare_and_swap(
            &fixture.database,
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        AiMessageRecord::insert(
            &fixture.database,
            CreateAiMessageRecordInput {
                id: fixture.lease.input_message_id(),
                session_id: session.id,
                sequence: 1,
                message_role: "user".to_owned(),
                author_principal_kind: Some("user".to_owned()),
                author_subject: Some(fixture.principal.subject().to_owned()),
                client_message_id: Some(Uuid::new_v4()),
                content_hash: Some("c".repeat(64)),
                run_id: Some(fixture.lease.run_id().0),
                provider_kind: None,
                provider_model: None,
                protected_preview: None,
                block_count: 1,
                completion_state: "complete".to_owned(),
                finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
                content_purged_at: None,
            },
        )
        .await
        .unwrap();
        let descriptor = AiProviderSessionDescriptor::new(
            base.provider_kind.clone(),
            "mock-profile",
            base.request.model.clone(),
            "a".repeat(64),
            "responses/v1",
            "b".repeat(64),
        )
        .unwrap();
        let claim = sessions
            .bind_for_run(
                &fixture.lease,
                AiProviderSessionBindRequest::new(
                    descriptor,
                    AiProviderSessionCursor::new("test.thread", "native-test-thread").unwrap(),
                    "c".repeat(64),
                    None,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let (consequential, approvals) = consequential_test_service(&fixture);
        let consequential = consequential.with_provider_session_service(sessions.clone());
        let applications = automatic_mutation_service(&fixture, fixture.audit.clone());
        let mut result = static_automatic_result(&fixture, "review");
        result.provider_kind = base.provider_kind.clone();
        result.provider_model = base.request.model.clone();
        result.request_snapshot = base.request.clone();
        result.model_inference_manifest = base.transfers[0].clone();
        result.budget_reservation_id = budget.id();
        result.provider_session_claim = Some(claim);
        let context = |index| {
            AiApplicationToolCallContext::new(
                0,
                index,
                fixture.scope.clone(),
                "native-test",
                budget.id().0.to_string(),
            )
            .unwrap()
        };
        let mut active = fixture.lease.clone();
        let mut completed = Vec::new();
        if earlier_automatic {
            let mut first = result.tool_calls[0].clone();
            first.call_id = "earlier-automatic".to_owned();
            first.arguments = json!({"recordId":"ordinary"});
            result.tool_calls.insert(0, first);
            let outcome = applications
                .execute_automatic_mutation(
                    &active,
                    &result,
                    context(0),
                    automatic_mutation_route(),
                )
                .await
                .unwrap();
            let persisted = outcome.persisted().unwrap().clone();
            active = persisted.lease().clone();
            completed.push(persisted);
        }
        let prepared = consequential
            .prepare_native_approval(&active, &result, context(pending_index))
            .await
            .unwrap();
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            pending_index
        );
        let receipt = consequential
            .prepare_native_approval_receipt(
                prepared.lease(),
                &prepared,
                &automatic_mutation_route(),
            )
            .await
            .unwrap();
        assert_eq!(
            receipt.kind(),
            crate::AiNativeToolControlKind::ApprovalPending
        );
        let mut second = result.tool_calls[pending_index].clone();
        second.call_id = "later-write".to_owned();
        second.arguments = json!({"recordId":"ordinary"});
        result.tool_calls.push(second);
        let paused = consequential
            .pause_native_consequential_call(
                receipt.lease(),
                &result,
                context(pending_index + 1),
                &prepared,
                &automatic_mutation_route(),
            )
            .await
            .unwrap();
        assert_eq!(
            paused.kind(),
            crate::AiNativeToolControlKind::ConsequentialCallsPaused
        );
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            pending_index
        );
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").unwrap())
            .unwrap();
        result.tool_calls.push(AiProviderToolCall {
            call_id: "later-read".to_owned(),
            tool_id: descriptor.id.clone(),
            provider_name: "records_read".to_owned(),
            tool_fingerprint: descriptor.fingerprint.clone(),
            arguments: json!({"recordId":"record-1"}),
        });
        let read = applications
            .execute_read_only(
                paused.lease(),
                &result,
                context(pending_index + 2),
                automatic_mutation_route(),
            )
            .await
            .unwrap();
        assert_eq!(read.state(), AiApplicationToolCallState::Completed);
        completed.push(read.clone());
        result.interactive_tool_results = completed;
        result.native_control_receipts = vec![receipt, paused];
        let evidence = result.native_outcome_checkpoint_values().unwrap();
        assert_eq!(
            evidence
                .iter()
                .map(|value| value["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            if earlier_automatic {
                vec![
                    "Application",
                    "FrameworkControl",
                    "FrameworkControl",
                    "Application",
                ]
            } else {
                vec!["FrameworkControl", "FrameworkControl", "Application"]
            }
        );
        assert_eq!(evidence[pending_index]["controlKind"], "ApprovalPending");
        assert_eq!(
            evidence[pending_index + 1]["controlKind"],
            "ConsequentialCallsPaused"
        );
        let mut guard = crate::AiAgentLoopGuard::new(
            &fixture.lease,
            crate::AiAgentLoopLimits::new(4, 8).unwrap(),
        );
        assert_eq!(
            guard.observe_provider_turn(&result).unwrap(),
            crate::AiAgentLoopTurn::Completed
        );
        assert_eq!(guard.total_tool_calls(), call_count);
        assert!(
            AiApprovalRecord::query(fixture.database.pool())
                .limit(1)
                .fetch_all()
                .await
                .unwrap()
                .is_empty(),
            "no approval is published while provider accounting is uncertain"
        );
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
        let stored = crate::persistence::AiNativeApprovalCandidateRecord::find_by_id(
            &fixture.database,
            &prepared.tool_call_id().0,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(stored.state, "prepared");
        assert!(stored.final_approval_id.is_none());
        let mut altered = result.clone();
        altered.native_control_receipts[1].provider_call_id = "swapped".to_owned();
        assert!(altered.native_outcome_checkpoint_values().is_err());
        fixture
            .budget_service
            .reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: budget.id(),
                    attempt_id: fixture.lease.attempt_id(),
                    lease_generation: fixture.lease.lease_generation(),
                    actual: Some(result.usage()),
                    cached_input_tokens: Some(0),
                    outcome: AiBudgetReconciliationOutcome::Commit,
                },
            )
            .await
            .unwrap();
        let checkpoints = Arc::new(OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(NativeOutcomeFailureProtector(outcome_failure.clone())),
            Arc::new(NativeTestRuleResolver),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::seconds(30)).unwrap(),
        ));
        let (_, usage) = test_rule_checkpoint(&fixture.scope, &[&result], call_count as usize);
        let rules = native_test_rules(fixture.scope.clone());
        let source_lease = checkpoints
            .persist_native_approval_provider_turn(
                read.lease(),
                &result,
                &prepared,
                &fixture.scope,
                "native-test",
                &automatic_mutation_route(),
                &rules,
                usage,
                1,
                call_count,
            )
            .await
            .unwrap();
        let wait = consequential
            .finalize_prepared_approval(
                &source_lease,
                &result,
                &prepared,
                OffsetDateTime::now_utc() + Duration::minutes(5),
                false,
            )
            .await
            .unwrap();
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &wait.approval_id().0)
            .await
            .unwrap()
            .unwrap();
        approvals
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: approval.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: approval.row_version,
                },
            )
            .await
            .unwrap();
        if recovery == NativeRecovery::ClaimWithHiddenFirstCall {
            // The cohort check sees an incomplete set and reports `Conflict`,
            // so the claim expires this approval and continues.
            let mut database = fixture.database.clone();
            database.set_row_policy(HideFirstToolCall);
            let runs = OrmAiRunService::new(
                database,
                Arc::new(agql_auth::SystemClock),
                crate::AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
                    .unwrap(),
            );
            let claimed = runs
                .claim_next_approved("native-filtered-claim")
                .await
                .expect("an unverifiable approval must not fail the claim");
            assert!(claimed.is_none());
            let expired = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(expired.state, "expired");
            assert_eq!(expired.consumed_uses, 0);
            return;
        }
        let claimed = fixture
            .run_service
            .claim_next_approved("native-resume")
            .await
            .unwrap()
            .unwrap();
        assert!(claimed.lease().lease_generation() > fixture.lease.lease_generation());
        assert!(
            fixture
                .run_service
                .validate_native_approved_budget(
                    claimed.lease(),
                    claimed.approval_id(),
                    claimed.tool_call_id(),
                    Uuid::new_v4()
                )
                .await
                .is_err()
        );
        assert!(
            fixture
                .run_service
                .validate_native_approved_budget(
                    claimed.lease(),
                    crate::AiApprovalId::new(),
                    claimed.tool_call_id(),
                    budget.id().0
                )
                .await
                .is_err()
        );
        fixture
            .run_service
            .validate_native_approved_budget(
                claimed.lease(),
                claimed.approval_id(),
                claimed.tool_call_id(),
                budget.id().0,
            )
            .await
            .unwrap();
        let resume = OrmAiSupervisedResumeService::new(
            fixture.run_service.clone(),
            checkpoints.clone(),
            Arc::new(consequential),
        );
        fixture.tool_policy_version.store(2, Ordering::SeqCst);
        assert!(
            resume.execute_claimed(&claimed).await.is_err(),
            "changed host policy must reject before consuming approval or executing"
        );
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            pending_index
        );
        let unchanged = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.state, "resume_claimed");
        assert_eq!(unchanged.consumed_uses, 0);
        fixture.tool_policy_version.store(1, Ordering::SeqCst);
        outcome_failure.store(fail_outcome, Ordering::SeqCst);
        let resumed = resume.execute_claimed(&claimed).await.unwrap();
        if fail_outcome {
            assert!(matches!(
                resumed,
                crate::AiSupervisedResumeOutcome::RecoveryRequired { .. }
            ));
            assert_eq!(
                fixture.completed_executions.load(Ordering::SeqCst),
                pending_index + 1
            );
            let row = AiRunRecord::find_by_id(&fixture.database, &claimed.lease().run_id().0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.state, "recovery_required");
            assert_eq!(
                row.latest_checkpoint_id,
                claimed.lease().latest_checkpoint_id()
            );
            let consumed = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(consumed.state, "consumed");
            assert_eq!(consumed.consumed_uses, 1);
            assert!(resume.execute_claimed(&claimed).await.is_err());
            fixture.run_service.recover_expired_leases().await.unwrap();
            assert!(
                fixture
                    .run_service
                    .claim_next("native-no-replay")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                fixture
                    .run_service
                    .claim_next_approved("native-no-replay")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                fixture.completed_executions.load(Ordering::SeqCst),
                pending_index + 1
            );
            return;
        }
        let protected = resumed
            .checkpointed()
            .expect("native exact effect should checkpoint");
        assert_eq!(protected.provider_turns(), 1);
        assert_eq!(protected.total_tool_calls(), call_count);
        assert_eq!(protected.rule_usage().steps(), u64::from(call_count) + 1);
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            pending_index + 1,
            "earlier effects are not replayed and later write stays paused"
        );
        if recovery != NativeRecovery::Adopt {
            let run_id = protected.lease().run_id().0;
            let approval_id = approval.id;
            let corrupt = matches!(
                recovery,
                NativeRecovery::CorruptGraph | NativeRecovery::MissingFirstCall
            );
            let missing_first = recovery == NativeRecovery::MissingFirstCall;
            fixture
                .database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        tx.update_by_id::<AiRunRecord>(
                            &run_id,
                            UpdateAiRunRecordInput {
                                lease_expires_at: Some(Some(0)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        if missing_first {
                            let first = tx
                                .query::<AiToolCallRecord>()
                                .filter(AiToolCallRecordWhereInput {
                                    run_id: Some(UuidFilter {
                                        eq: Some(run_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .limit(16)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?
                                .into_iter()
                                .find(|call| call.tool_call_index == 0)
                                .expect("call index 0 should exist");
                            tx.delete_by_id::<AiToolCallRecord>(&first.id)
                                .await
                                .map_err(OrmPublicError::from)?;
                        } else if corrupt {
                            // The approval no longer matches its candidate's
                            // binding: two persisted rows disagree.
                            tx.update_by_id::<AiApprovalRecord>(
                                &approval_id,
                                crate::persistence::UpdateAiApprovalRecordInput {
                                    binding_hash: Some("0".repeat(64)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        }
                        Ok(())
                    })
                })
                .await
                .expect("test fixture update should commit");
            let before = AiRunRecord::find_by_id(&fixture.database, &run_id)
                .await
                .unwrap()
                .unwrap();
            let mut database = fixture.database.clone();
            if recovery == NativeRecovery::RefusedRead {
                database.set_entity_policy(RefuseCandidateReads);
            }
            if recovery == NativeRecovery::HiddenFirstCall {
                database.set_row_policy(HideFirstToolCall);
            }
            let runs = OrmAiRunService::new(
                database,
                Arc::new(agql_auth::SystemClock),
                crate::AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
                    .unwrap(),
            );
            let report = runs
                .recover_expired_leases()
                .await
                .expect("native recovery should complete its pass");
            let after = AiRunRecord::find_by_id(&fixture.database, &run_id)
                .await
                .unwrap()
                .unwrap();
            if corrupt {
                assert_eq!(report.quarantined, 1, "{report:?}");
                assert_eq!(after.state, "recovery_required");
                assert_eq!(
                    after.error_code.as_deref(),
                    Some("lease_recovery_state_invalid")
                );
            } else {
                assert_eq!(report.skipped, 1, "{report:?}");
                assert_eq!(report.quarantined, 0);
                assert_eq!(after.state, before.state);
                assert_eq!(after.attempt_id, before.attempt_id);
                assert!(after.recovery_examined_at > 0);
            }
            return;
        }
        let adopted = checkpoints
            .adopt_classified_mutation_batch(protected.lease())
            .await
            .unwrap()
            .unwrap();
        let crate::AiAdoptedClassifiedMutationBatch::Supervised(adopted) = adopted else {
            panic!("native outcome uses supervised adoption proof")
        };
        assert!(matches!(
            adopted.continuation().input(),
            [ModelInputBlock::Json { .. }]
        ));
        let next = checkpoints
            .consume_supervised_before_provider(protected.lease(), &adopted)
            .await
            .unwrap();
        assert!(next.latest_checkpoint_id().is_none());
        assert!(
            checkpoints
                .consume_supervised_before_provider(&next, &adopted)
                .await
                .is_err()
        );
    }

    #[cfg(feature = "provider-grok-acp")]
    #[tokio::test]
    async fn grok_wire_dynamic_calls_complete_through_retained_executor() {
        assert_grok_wire_dynamic_calls(8, false, false).await;
    }

    #[cfg(feature = "provider-grok-acp")]
    #[tokio::test]
    async fn grok_last_tool_slot_returns_durable_limit_and_still_finishes() {
        assert_grok_wire_dynamic_calls(3, false, false).await;
    }

    #[cfg(feature = "provider-grok-acp")]
    #[tokio::test]
    async fn grok_stationary_end_turn_settles_persisted_tools_once_and_explains_partial_work() {
        assert_grok_wire_dynamic_calls(8, true, false).await;
    }

    #[cfg(feature = "provider-grok-acp")]
    #[tokio::test]
    async fn schema_invalid_dynamic_call_then_correction_completes_the_retained_executor() {
        assert_grok_wire_dynamic_calls(8, false, true).await;
    }

    #[cfg(feature = "provider-grok-acp")]
    async fn assert_grok_wire_dynamic_calls(
        maximum_calls: usize,
        stationarity: bool,
        invalid_first: bool,
    ) {
        use crate::providers::{AiGrokAcpProvider, AiGrokAcpRegistration, ExecutorWireFactory};
        let seed = fixture(vec![]).await;
        let tools = tool_plan(&seed).request.tools;
        let registration = Arc::new(
            AiGrokAcpRegistration::new(
                "mock-profile".into(),
                "grok-4.7".into(),
                "a".repeat(64),
                "1.0.40".into(),
                "test-wire-only".into(),
                crate::ModelReasoningEffortProfile::new(
                    "grok-4.7",
                    [crate::ModelReasoningEffort::Low],
                    crate::ModelReasoningEffort::Low,
                )
                .unwrap(),
                crate::ModelReasoningEffort::Low,
                "Use authorized tools".into(),
                tools,
                16384,
                2048,
                8,
            )
            .unwrap()
            .with_usage_model("grok-4.7-build".into())
            .unwrap()
            .with_retained_namespace("d".repeat(64))
            .unwrap(),
        );
        let provider = Arc::new(
            AiGrokAcpProvider::new(
                registration.clone(),
                Arc::new(ExecutorWireFactory {
                    stationarity,
                    invalid_first,
                }),
                2,
                std::time::Duration::from_secs(5),
            )
            .unwrap(),
        );
        let fixture = fixture_with_optional_provider(
            MockProvider::new(vec![]),
            Arc::new(AllowAccess),
            true,
            Some(provider),
        )
        .await;
        let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
            .await
            .expect("session lookup should succeed")
            .expect("session should exist");
        let update = AiSessionRecord::compare_and_swap(
            &fixture.database,
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("session watermark update should succeed");
        assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
        AiMessageRecord::insert(
            &fixture.database,
            CreateAiMessageRecordInput {
                id: fixture.lease.input_message_id(),
                session_id: fixture.lease.session_id().0,
                sequence: 1,
                message_role: "user".to_owned(),
                author_principal_kind: Some("user".to_owned()),
                author_subject: Some(fixture.principal.subject().to_owned()),
                client_message_id: Some(Uuid::new_v4()),
                content_hash: Some("c".repeat(64)),
                run_id: Some(fixture.lease.run_id().0),
                provider_kind: None,
                provider_model: None,
                protected_preview: None,
                block_count: 1,
                completion_state: "complete".to_owned(),
                finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
                content_purged_at: None,
            },
        )
        .await
        .expect("input message should insert");

        let sessions = Arc::new(
            OrmAiProviderSessionService::new(
                fixture.database.clone(),
                Arc::new(AllowAccess),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(SystemClock),
                AiProviderSessionLimits::default(),
                Duration::minutes(5),
            )
            .unwrap(),
        );
        let mut base = tool_plan(&fixture);
        base.request.model = "grok-4.7".into();
        base.request.instructions.clear();
        base.request.reasoning_effort = crate::ModelReasoningEffort::Low;
        base.budget.provider_kind = ProviderKind::LocalHarness;
        base.budget.model = base.request.model.clone();
        base.budget.reasoning_effort = base.request.reasoning_effort;
        base.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().into();
        base.transfers[0].model = base.request.model.clone();
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        let plan = AiProviderCallPlan::new_with_tools(
            ProviderKind::LocalHarness,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            &static_read_policy(&fixture),
        )
        .unwrap();
        let descriptor = AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.model(),
            registration.session_fingerprint(),
            registration.protocol_version(),
            "b".repeat(64),
        )
        .unwrap();
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536)
                .unwrap()
                .with_maximum_tool_calls(maximum_calls)
                .unwrap(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let result = executor
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                plan,
                AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64)).unwrap(),
                sessions,
                Some(Arc::new(PersistingDynamicToolExecution {
                    service: automatic_mutation_service(&fixture, fixture.audit.clone()),
                    scope: fixture.scope.clone(),
                    calls: calls.clone(),
                })),
            )
            .await
            .expect("real Grok wire callbacks must complete the retained executor");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            if maximum_calls == 3 || invalid_first {
                2
            } else {
                3
            }
        );
        if maximum_calls == 3 {
            let last = result.interactive_tool_results().last().unwrap();
            let Some(ModelInputBlock::ToolResult { output, .. }) = last.model_input() else {
                panic!("limit response must reach provider")
            };
            assert_eq!(
                output,
                &crate::AiApplicationToolFailureEnvelope::new(
                    crate::AiApplicationToolFailureCode::ToolCallLimitReached
                )
                .to_json()
            );
            assert_eq!(output["retryable"], false);
        }
        if stationarity {
            assert!(result.events().iter().any(|event| matches!(event, ProviderEvent::TextDelta { text } if text.contains("repeated-activity limit") && text.contains("incomplete"))));
        }
        if invalid_first {
            assert_eq!(
                result.interactive_tool_results()[0].model_input().unwrap(),
                &ModelInputBlock::ToolResult {
                    call_id: result.tool_calls()[0].call_id().to_owned(),
                    tool_id: result.tool_calls()[0].tool_id().as_str().to_owned(),
                    output: crate::AiApplicationToolFailureEnvelope::new(
                        crate::AiApplicationToolFailureCode::InvalidArguments
                    )
                    .to_json()
                }
            );
        }
        assert_eq!(result.tool_calls().len(), 3);
        assert_eq!(result.interactive_tool_results.len(), 3);
        for (call, persisted) in result
            .tool_calls()
            .iter()
            .zip(result.interactive_tool_results())
        {
            assert_eq!(call.call_id(), persisted.provider_call_id());
            assert_eq!(call.tool_fingerprint(), registration.tools()[0].fingerprint);
            assert_eq!(
                call.arguments(),
                &if invalid_first && call.call_id() == result.tool_calls()[0].call_id() {
                    json!({"recordId":false})
                } else {
                    json!({"recordId":"54"})
                }
            );
        }
        assert_eq!(result.usage().input_tokens, 29390);
        assert_eq!(result.usage().output_tokens, 3000);
        assert_eq!(reservation_state(&fixture.database).await, "committed");
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    struct PersistingDynamicToolExecution {
        service: OrmAiApplicationToolCallService,
        scope: AiScope,
        calls: Arc<AtomicUsize>,
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[async_trait]
    impl AiProviderDynamicToolExecution for PersistingDynamicToolExecution {
        async fn execute_dynamic_tool(
            &self,
            lease: &AiRunLease,
            result: &AiProviderCallResult,
            index: usize,
        ) -> Result<AiPersistedApplicationToolCall, AiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.service
                .execute_read_only(
                    lease,
                    result,
                    AiApplicationToolCallContext::new(
                        0,
                        index,
                        self.scope.clone(),
                        "dynamic-denial-test",
                        "provider-turn-1",
                    )?,
                    AiToolResultEgressRoute::new(
                        "mock-profile",
                        "local-mock",
                        AiDestinationTrust::Local,
                        "continue_authorized_tool_result",
                        "none",
                        "egress-v1",
                    )?,
                )
                .await
        }
        async fn persist_dynamic_failure(
            &self,
            lease: &AiRunLease,
            result: &AiProviderCallResult,
            index: usize,
            code: crate::AiApplicationToolFailureCode,
        ) -> Result<AiPersistedApplicationToolCall, AiError> {
            self.service
                .persist_safe_read_failure(
                    lease,
                    result,
                    AiApplicationToolCallContext::new(
                        0,
                        index,
                        self.scope.clone(),
                        "dynamic-limit-test",
                        "provider-turn-1",
                    )?,
                    AiToolResultEgressRoute::new(
                        "mock-profile",
                        "local-mock",
                        AiDestinationTrust::Local,
                        "continue_authorized_tool_result",
                        "none",
                        "egress-v1",
                    )?,
                    code,
                )
                .await
        }
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    struct CancelledAfterPersistence {
        inner: PersistingDynamicToolExecution,
        latest: Mutex<Option<AiRunLease>>,
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[async_trait]
    impl AiProviderDynamicToolExecution for CancelledAfterPersistence {
        async fn execute_dynamic_tool(
            &self,
            lease: &AiRunLease,
            result: &AiProviderCallResult,
            index: usize,
        ) -> Result<AiPersistedApplicationToolCall, AiError> {
            let persisted = self
                .inner
                .execute_dynamic_tool(lease, result, index)
                .await?;
            *self.latest.lock().await = Some(persisted.lease().clone());
            Err(AiError::Conflict)
        }

        async fn failed_callback_lease(&self) -> Option<AiRunLease> {
            self.latest.lock().await.clone()
        }

        async fn persist_dynamic_failure(
            &self,
            lease: &AiRunLease,
            result: &AiProviderCallResult,
            index: usize,
            code: crate::AiApplicationToolFailureCode,
        ) -> Result<AiPersistedApplicationToolCall, AiError> {
            let persisted = self
                .inner
                .persist_dynamic_failure(lease, result, index, code)
                .await?;
            *self.latest.lock().await = Some(persisted.lease().clone());
            Err(AiError::Conflict)
        }
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[tokio::test]
    async fn durably_denied_dynamic_result_keeps_current_lease_without_disclosure() {
        assert_denied_dynamic_result(8, false).await;
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[tokio::test]
    async fn limit_response_audit_denial_never_executes_or_discloses() {
        assert_denied_dynamic_result(1, false).await;
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[tokio::test]
    async fn native_post_persistence_cancellation_retains_current_fence_and_effect_evidence() {
        assert_denied_dynamic_result(8, true).await;
        assert_denied_dynamic_result(1, true).await;
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    async fn assert_denied_dynamic_result(
        maximum_tool_calls: usize,
        cancelled_after_persist: bool,
    ) {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("denied-response".into()),
            },
            ProviderEvent::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("denied-response".into()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        );
        let result = executor
            .execute(&fixture.lease, tool_plan(&fixture))
            .await
            .unwrap();
        let call = ProviderDynamicToolCall::from_definition(
            "denied-response",
            "denied-call",
            &result.request_snapshot.tools[0],
            json!({"recordId":"54"}),
        )
        .unwrap();
        let lease = Arc::new(Mutex::new(fixture.lease.clone()));
        let executions = Arc::new(AtomicUsize::new(0));
        let inner = PersistingDynamicToolExecution {
            service: automatic_mutation_service(
                &fixture,
                if cancelled_after_persist {
                    fixture.audit.clone()
                } else {
                    Arc::new(FailAudit)
                },
            ),
            scope: fixture.scope.clone(),
            calls: executions.clone(),
        };
        let execution: Arc<dyn AiProviderDynamicToolExecution> = if cancelled_after_persist {
            Arc::new(CancelledAfterPersistence {
                inner,
                latest: Mutex::new(None),
            })
        } else {
            Arc::new(inner)
        };
        let responder = DynamicToolResponder {
            runtime: fixture.runtime.clone(),
            maximum_image_units: 0,
            allocated_image_units: Mutex::new(0),
            allocated_image_bytes: Mutex::new(0),
            disclosed_image_units: Mutex::new(0),
            lease: lease.clone(),
            execution,
            session_id: fixture.lease.session_id(),
            run_id: fixture.lease.run_id(),
            attempt_id: fixture.lease.attempt_id(),
            lease_generation: fixture.lease.lease_generation(),
            provider_kind: result.provider_kind.clone(),
            provider_model: result.provider_model.clone(),
            budget_reservation_id: result.budget_reservation_id,
            previous_response_id: None,
            previous_continuation_reference: None,
            request_snapshot: result.request_snapshot.clone(),
            model_inference_manifest: result.model_inference_manifest.clone(),
            maximum_tool_calls,
            allows_native_control: false,
            provider_session_claim: None,
            callbacks: Mutex::new(()),
            calls: Mutex::new(Vec::new()),
            results: Mutex::new(Vec::new()),
            schema_rejections: Mutex::new(BTreeSet::new()),
        };
        assert!(matches!(
            responder.respond(call.clone()).await,
            Err(ProviderError::Rejected)
        ));
        assert!(
            responder.results().await.is_empty(),
            "denied data must not enter provider results"
        );
        let calls = AiToolCallRecord::query(fixture.database.pool())
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(fixture.lease.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(2)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].state,
            if cancelled_after_persist {
                if maximum_tool_calls == 1 {
                    "execution_failed"
                } else {
                    "completed"
                }
            } else {
                "egress_audit_failed"
            }
        );
        assert!(calls[0].completed_at.is_some());
        assert!(calls[0].protected_result.is_some());
        assert_eq!(
            executions.load(Ordering::SeqCst),
            usize::from(maximum_tool_calls > 1)
        );
        assert!(matches!(
            responder.respond(call).await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(
            executions.load(Ordering::SeqCst),
            usize::from(maximum_tool_calls > 1),
            "denial must not replay execution"
        );
        fixture
            .run_service
            .finish(
                &lease.lock().await.clone(),
                crate::AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "provider_turn_uncertain",
                    Some("provider_turn_uncertain".into()),
                    None,
                )
                .unwrap(),
            )
            .await
            .expect("denied result must preserve the renewed fence for terminal recovery");
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "recovery_required");
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[tokio::test]
    async fn schema_invalid_dynamic_call_is_durably_rejected_without_execution() {
        assert_invalid_dynamic_result(false).await;
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    #[tokio::test]
    async fn schema_invalid_dynamic_call_audit_failure_preserves_fence_and_denies_egress() {
        assert_invalid_dynamic_result(true).await;
    }

    #[cfg(any(feature = "provider-codex-app-server", feature = "provider-grok-acp"))]
    async fn assert_invalid_dynamic_result(audit_denied: bool) {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("denied-response".into()),
            },
            ProviderEvent::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("denied-response".into()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
        );
        let result = executor
            .execute(&fixture.lease, tool_plan(&fixture))
            .await
            .unwrap();
        let call = crate::ProviderInvalidDynamicToolCall::from_definition(
            "denied-response",
            "denied-call",
            &result.request_snapshot.tools[0],
            json!({"recordId":false}),
        )
        .unwrap();
        let lease = Arc::new(Mutex::new(fixture.lease.clone()));
        let executions = Arc::new(AtomicUsize::new(0));
        let responder = DynamicToolResponder {
            runtime: fixture.runtime.clone(),
            maximum_image_units: 0,
            allocated_image_units: Mutex::new(0),
            allocated_image_bytes: Mutex::new(0),
            disclosed_image_units: Mutex::new(0),
            lease: lease.clone(),
            execution: Arc::new(PersistingDynamicToolExecution {
                service: automatic_mutation_service(
                    &fixture,
                    if audit_denied {
                        Arc::new(FailAudit)
                    } else {
                        fixture.audit.clone()
                    },
                ),
                scope: fixture.scope.clone(),
                calls: executions.clone(),
            }),
            session_id: fixture.lease.session_id(),
            run_id: fixture.lease.run_id(),
            attempt_id: fixture.lease.attempt_id(),
            lease_generation: fixture.lease.lease_generation(),
            provider_kind: result.provider_kind.clone(),
            provider_model: result.provider_model.clone(),
            budget_reservation_id: result.budget_reservation_id,
            previous_response_id: None,
            previous_continuation_reference: None,
            request_snapshot: result.request_snapshot.clone(),
            model_inference_manifest: result.model_inference_manifest.clone(),
            maximum_tool_calls: 8,
            allows_native_control: false,
            provider_session_claim: None,
            callbacks: Mutex::new(()),
            calls: Mutex::new(Vec::new()),
            results: Mutex::new(Vec::new()),
            schema_rejections: Mutex::new(BTreeSet::new()),
        };
        let rejected = responder.reject_invalid_arguments(call.clone()).await;
        if audit_denied {
            assert!(matches!(rejected, Err(ProviderError::Rejected)));
            assert!(responder.results().await.is_empty());
        } else {
            let response = rejected.expect("a schema error must return a durable correction");
            assert_eq!(
                response.output(),
                &crate::AiApplicationToolFailureEnvelope::new(
                    crate::AiApplicationToolFailureCode::InvalidArguments
                )
                .to_json()
            );
            assert_eq!(responder.results().await.len(), 1);
        }
        let calls = AiToolCallRecord::query(fixture.database.pool())
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(fixture.lease.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(2)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].state,
            if audit_denied {
                "egress_audit_failed"
            } else {
                "execution_failed"
            }
        );
        assert!(calls[0].completed_at.is_some());
        assert!(calls[0].protected_result.is_some());
        assert_eq!(
            executions.load(Ordering::SeqCst),
            0,
            "invalid calls must never execute"
        );
        assert!(matches!(
            responder.reject_invalid_arguments(call).await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(
            executions.load(Ordering::SeqCst),
            0,
            "duplicates must not execute"
        );
        fixture
            .run_service
            .finish(
                &lease.lock().await.clone(),
                crate::AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "provider_turn_uncertain",
                    Some("provider_turn_uncertain".into()),
                    None,
                )
                .unwrap(),
            )
            .await
            .expect("denied result must preserve the renewed fence for terminal recovery");
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "recovery_required");
    }

    #[tokio::test]
    async fn registered_tool_result_is_protected_audited_fenced_and_chainable() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("tool-response-1".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "call-1".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "call-1".to_owned(),
                delta: "{\"recordId\":\"54\"}".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "call-1".to_owned(),
                arguments: json!({"recordId": "54"}),
            },
            ProviderEvent::Usage {
                input_tokens: 18,
                output_tokens: 7,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("tool-response-1".to_owned()),
            },
        ])
        .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let provider_result = executor
            .execute(&fixture.lease, tool_plan(&fixture))
            .await
            .expect("registered tool request should normalize");
        assert_eq!(provider_result.tool_calls().len(), 1);

        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
        );
        assert_eq!(
            guard
                .observe_provider_turn(&provider_result)
                .expect("first tool turn should bind"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 0,
                call_count: 1,
            }
        );
        let service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        let call_context = AiApplicationToolCallContext::new(
            0,
            0,
            fixture.scope.clone(),
            "tool-loop-test",
            "provider-turn-1",
        )
        .expect("test call context should validate");
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_authorized_tool_result",
            "none",
            "egress-v1",
        )
        .expect("test tool-result route should validate");
        let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        );
        let (rules, provider_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
        let checkpointed_lease = checkpoint_service
            .persist_provider_turn(
                &fixture.lease,
                &provider_result,
                &fixture.scope,
                "tool-loop-test",
                &route,
                &rules,
                provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("provider result should be durably checkpointed");
        let persisted = service
            .execute_read_only(
                &checkpointed_lease,
                &provider_result,
                call_context,
                route.clone(),
            )
            .await
            .expect("tool should execute through the resolver and durable fence");
        assert_eq!(persisted.state(), AiApplicationToolCallState::Completed);
        guard
            .observe_tool_result(&persisted)
            .expect("durable result should match the pending provider call");

        let mut record = AiToolCallRecord::find_by_id(&fixture.database, &persisted.id().0)
            .await
            .expect("tool call lookup should succeed")
            .expect("tool call should exist");
        assert_eq!(record.state, "completed");
        assert_eq!(record.provider_call_id, "call-1");
        assert_eq!(
            record.authorization_policy_version.as_deref(),
            Some("tool-policy-v1")
        );
        assert!(record.result_egress_decision_id.is_some());
        assert_eq!(
            record
                .protected_arguments
                .as_ref()
                .and_then(|value| value.get("protection"))
                .and_then(serde_json::Value::as_str),
            Some("database_managed")
        );

        let lifecycle_events = AiSessionEventRecord::query(fixture.database.pool())
            .filter(AiSessionEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(fixture.lease.session_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(100)
            .fetch_all()
            .await
            .expect("session lifecycle events should load");
        let started = lifecycle_events
            .iter()
            .filter(|event| event.event_type == "application_tool_started")
            .collect::<Vec<_>>();
        let completed = lifecycle_events
            .iter()
            .filter(|event| event.event_type == "application_tool_completed")
            .collect::<Vec<_>>();
        assert_eq!(started.len(), 1);
        assert_eq!(completed.len(), 1);
        assert!(started[0].sequence < completed[0].sequence);
        let inbox_events = AiInboxEventRecord::query(fixture.database.pool())
            .filter(AiInboxEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(fixture.lease.session_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(100)
            .fetch_all()
            .await
            .expect("inbox lifecycle events should load");
        assert_eq!(
            inbox_events
                .iter()
                .filter(|event| event.event_type == "application_tool_started")
                .count(),
            1
        );
        assert_eq!(
            inbox_events
                .iter()
                .filter(|event| event.event_type == "application_tool_completed")
                .count(),
            1
        );

        let preview_allowed = Arc::new(AtomicBool::new(true));
        let preview_service = OrmAiToolCallResultPreviewService::new(
            fixture.database.clone(),
            fixture.runtime.clone(),
            Arc::new(RecordIdPreviewAuthorizer(preview_allowed.clone())),
        );
        let preview = preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("current owner preview should resolve")
            .expect("reviewed browser preview should be present");
        assert_eq!(preview.run_id, fixture.lease.run_id().0);
        assert_eq!(preview.tool_id, "records.read");
        assert_eq!(
            preview.arguments.map(|arguments| arguments.0),
            Some(json!({"recordId": "54"}))
        );
        assert_eq!(preview.preview.0, json!({"record": {"recordId": "54"}}));
        // Delegated and sessionless request credentials never read a preview
        // through the full user they were derived from.
        for grant_kind in [
            agql_auth::AccessTokenGrantKind::SessionBoundDelegation,
            agql_auth::AccessTokenGrantKind::Sessionless,
        ] {
            let AuthPrincipal::User(mut refused) = fixture.principal.clone() else {
                unreachable!("tool fixture principal is a user session")
            };
            refused.token_claims.grant_kind = Some(grant_kind);
            refused.token_claims.actor = Some(agql_auth::ActorIdentity {
                sub: "ai-coordinator".to_owned(),
                amr: vec!["service".to_owned()],
            });
            assert!(matches!(
                preview_service
                    .result_preview(
                        &AuthPrincipal::User(refused),
                        AiToolCallResultPreviewInput {
                            session_id: fixture.lease.session_id().0,
                            tool_call_id: persisted.id().0,
                        },
                    )
                    .await,
                Err(AiError::ReauthorizationFailed)
            ));
        }
        let result_only_preview_service = OrmAiToolCallResultPreviewService::new(
            fixture.database.clone(),
            fixture.runtime.clone(),
            Arc::new(ResultOnlyPreviewAuthorizer),
        );
        let result_only_preview = result_only_preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("result-only host preview should resolve")
            .expect("reviewed result preview should remain present");
        assert_eq!(result_only_preview.arguments, None);
        assert_eq!(
            result_only_preview.preview.0,
            json!({"record": {"recordId": "54"}})
        );
        // A host-bound projection resolves the stamped reference before
        // disclosure; a refusing projector discloses nothing.
        struct RefuseProjection;
        impl crate::AiPrincipalProjector for RefuseProjection {
            fn namespace(&self, _: &AuthPrincipal) -> Result<crate::AiPrincipalNamespace, AiError> {
                Err(AiError::Forbidden)
            }
        }
        let preview_input = AiToolCallResultPreviewInput {
            session_id: fixture.lease.session_id().0,
            tool_call_id: persisted.id().0,
        };
        let projected_preview = OrmAiToolCallResultPreviewService::new(
            fixture.database.clone(),
            fixture.runtime.clone(),
            Arc::new(RecordIdPreviewAuthorizer(preview_allowed.clone())),
        )
        .with_principal_projection(Arc::new(crate::AiPrincipalProjection::fixed(
            crate::AiPrincipalNamespace::new("host:preview").expect("namespace"),
        )))
        .result_preview(&fixture.principal, preview_input)
        .await
        .expect("projected owner preview should resolve")
        .expect("projected preview should be present");
        assert_eq!(
            projected_preview.preview.0,
            json!({"record": {"recordId": "54"}})
        );
        assert!(matches!(
            OrmAiToolCallResultPreviewService::new(
                fixture.database.clone(),
                fixture.runtime.clone(),
                Arc::new(RecordIdPreviewAuthorizer(preview_allowed.clone())),
            )
            .with_principal_projection(Arc::new(crate::AiPrincipalProjection::new(Arc::new(
                RefuseProjection
            ))))
            .result_preview(&fixture.principal, preview_input)
            .await,
            Err(AiError::ReauthorizationFailed)
        ));
        let successful_protected_result = record
            .protected_result
            .clone()
            .expect("successful result should remain protected");
        let successful_authorization_policy_version = record.authorization_policy_version.clone();
        let successful_authorization_state_digest = record.authorization_state_digest.clone();
        let successful_disclosure_schema_fingerprint = record.disclosure_schema_fingerprint.clone();
        let successful_result_classification = record.result_classification.clone();
        let protection_policy = fixture
            .runtime
            .content_protection_policy_resolver()
            .resolve(&fixture.principal, &fixture.scope)
            .await
            .expect("test protection policy should resolve");
        let safe_failure = AiApplicationToolFailureEnvelope::new(
            AiApplicationToolFailureCode::AuthorizationDenied,
        )
        .to_json();
        let protected_safe_failure = fixture
            .runtime
            .content_protector()
            .protect(
                &protection_policy,
                &ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: record.id.to_string(),
                    field: "protected_result".to_owned(),
                    scope: fixture.scope.clone(),
                },
                safe_failure.clone(),
            )
            .await
            .expect("safe failure should protect");
        record = fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                let protected_safe_failure = serde_json::to_value(protected_safe_failure)
                    .expect("protected failure should serialize");
                Box::pin(async move {
                    match tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                protected_result: Some(Some(protected_safe_failure)),
                                authorization_code: Some(Some(
                                    AiApplicationToolFailureCode::AuthorizationDenied
                                        .as_str()
                                        .to_owned(),
                                )),
                                authorization_policy_version: Some(None),
                                authorization_state_digest: Some(None),
                                result_classification: Some(Some("public".to_owned())),
                                state: Some("execution_failed".to_owned()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    }
                })
            })
            .await
            .expect("test call should become one safe failure");
        fixture.tool_policy_version.store(0, Ordering::SeqCst);
        assert!(matches!(
            preview_service
                .result_preview(
                    &fixture.principal,
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await,
            Err(AiError::Forbidden)
        ));
        fixture.tool_policy_version.store(1, Ordering::SeqCst);
        let failed_preview = preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("safe failed preview should resolve")
            .expect("safe failed preview should be visible");
        assert_eq!(failed_preview.classification, "public");
        assert_eq!(
            failed_preview.arguments.map(|arguments| arguments.0),
            Some(json!({"recordId": "54"}))
        );
        assert_eq!(failed_preview.preview.0, safe_failure);
        let no_preview_descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
            .expect("fixture should register a tool without browser preview");
        assert!(no_preview_descriptor.browser_result_preview.is_none());
        let failed_tool_id = record.tool_id.clone();
        let failed_tool_fingerprint = record.tool_fingerprint.clone();
        let no_preview_fingerprint = no_preview_descriptor.fingerprint.clone();
        record = fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    match tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                tool_id: Some("records.update".to_owned()),
                                tool_fingerprint: Some(no_preview_fingerprint),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    }
                })
            })
            .await
            .expect("test failure should bind a descriptor without browser preview");
        assert!(
            preview_service
                .result_preview(
                    &fixture.principal,
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await
                .expect("missing browser opt-in should be non-disclosing")
                .is_none()
        );
        record = fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    match tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                tool_id: Some(failed_tool_id),
                                tool_fingerprint: Some(failed_tool_fingerprint),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    }
                })
            })
            .await
            .expect("test failure should restore its preview descriptor");
        record = fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    match tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                state: Some("egress_denied".to_owned()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    }
                })
            })
            .await
            .expect("test failure should become egress-denied");
        assert!(
            preview_service
                .result_preview(
                    &fixture.principal,
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await
                .expect("egress denial should be non-disclosing")
                .is_none()
        );
        record = fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    match tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                state: Some("execution_failed".to_owned()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    }
                })
            })
            .await
            .expect("test failure should restore its execution-failed state");
        record = fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    match tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                protected_result: Some(Some(successful_protected_result)),
                                authorization_code: Some(Some("allowed".to_owned())),
                                authorization_policy_version: Some(
                                    successful_authorization_policy_version,
                                ),
                                authorization_state_digest: Some(
                                    successful_authorization_state_digest,
                                ),
                                disclosure_schema_fingerprint: Some(
                                    successful_disclosure_schema_fingerprint,
                                ),
                                result_classification: Some(successful_result_classification),
                                state: Some("completed".to_owned()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    }
                })
            })
            .await
            .expect("test call should restore its successful result");
        assert!(matches!(
            preview_service
                .result_preview(
                    &fixture.principal,
                    AiToolCallResultPreviewInput {
                        session_id: Uuid::new_v4(),
                        tool_call_id: persisted.id().0,
                    },
                )
                .await,
            Err(AiError::NotFound)
        ));
        let foreign_principal = AuthPrincipal::from(
            AuthUser::new("foreign-preview-user".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    tenant_id: Some("other-tenant".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        );
        assert!(matches!(
            preview_service
                .result_preview(
                    &foreign_principal,
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await,
            Err(AiError::ReauthorizationFailed)
        ));
        preview_allowed.store(false, Ordering::SeqCst);
        assert!(
            preview_service
                .result_preview(
                    &fixture.principal,
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await
                .expect("current policy denial should be non-disclosing")
                .is_none()
        );
        assert_eq!(
            record
                .protected_result
                .as_ref()
                .and_then(|value| value.get("protection"))
                .and_then(serde_json::Value::as_str),
            Some("database_managed")
        );

        let continuation = guard
            .continuation()
            .expect("all exact tool results should permit one continuation");
        let (_, batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 1);
        let batch_lease = checkpoint_service
            .persist_tool_batch(
                persisted.lease(),
                &provider_result,
                std::slice::from_ref(&persisted),
                &continuation,
                &fixture.scope,
                "tool-loop-test",
                &route,
                &rules,
                batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("complete tool batch should be durably checkpointed");
        let run = AiRunRecord::find_by_id(&fixture.database, &batch_lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        let checkpoint_id = run
            .latest_checkpoint_id
            .expect("run should link the protected tool-batch checkpoint");
        let checkpoint = AiRunCheckpointRecord::find_by_id(&fixture.database, &checkpoint_id)
            .await
            .expect("checkpoint lookup should succeed")
            .expect("checkpoint should exist");
        assert_eq!(checkpoint.checkpoint_kind, "tool_batch_persisted");
        assert!(checkpoint.protected_state.is_some());
        let adopted = checkpoint_service
            .adopt_tool_batch(&batch_lease)
            .await
            .expect("current authority should validate the exact tool batch")
            .expect("linked tool batch should be adoptable");
        assert_eq!(adopted.checkpoint_id(), checkpoint_id);
        assert_eq!(adopted.provider_turns(), 1);
        assert_eq!(adopted.total_tool_calls(), 1);
        assert_eq!(adopted.scope(), &fixture.scope);
        let batch_lease = checkpoint_service
            .consume_before_provider(&batch_lease, adopted.checkpoint_id())
            .await
            .expect("validated checkpoint should be consumed once");
        assert_eq!(batch_lease.latest_checkpoint_id(), None);
        assert!(matches!(
            checkpoint_service
                .consume_before_provider(&batch_lease, checkpoint_id)
                .await,
            Err(AiError::Conflict)
        ));
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("tool should remain registered");
        let mut next_request = ModelRequest {
            model: "mock-model".to_owned(),
            instructions: vec!["Continue after the tool result".to_owned()],
            input: Vec::new(),
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::ProviderRetained,
            tools: mixed_read_definitions(&fixture),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        };
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let forged_base = plan(&fixture);
        let forged_request = ModelRequest {
            continuation: Some(ModelContinuation::ProviderResponse {
                response_id: "tool-response-1".to_owned(),
            }),
            continuation_mode: crate::ModelContinuationMode::ProviderRetained,
            input: vec![ModelInputBlock::ToolResult {
                call_id: "call-1".to_owned(),
                tool_id: descriptor.id.as_str().to_owned(),
                output: json!({"record": "forged"}),
            }],
            ..next_request.clone()
        };
        assert!(matches!(
            AiProviderCallPlan::new_with_tools(
                forged_base.provider_kind,
                forged_request,
                forged_base.budget,
                forged_base.transfers,
                "forged-continuation",
                fixture.runtime.tool_catalog(),
                &policy,
            ),
            Err(AiError::InvalidInput(_))
        ));
        let base = plan(&fixture);
        let next_plan = AiProviderCallPlan::new_continuation_with_read_capabilities(
            base.provider_kind,
            next_request,
            base.budget,
            base.transfers,
            "tool-loop-continuation",
            continuation,
            fixture.runtime.tool_catalog(),
            &policy,
            &fixture.generated_target_policy,
        )
        .expect("continuation should bind request and result manifests");
        assert_eq!(
            read_rule_binding_snapshot(&next_plan),
            read_rule_binding_snapshot(&mixed_read_plan(&fixture)),
            "provider-retained continuation must preserve both exact read capability bindings",
        );
        next_request = next_plan.request;
        assert!(matches!(
            next_request.continuation,
            Some(ModelContinuation::ProviderResponse { ref response_id })
                if response_id == "tool-response-1"
        ));
        assert!(matches!(
            next_request.input.as_slice(),
            [ModelInputBlock::ToolResult { call_id, tool_id, .. }]
                if call_id == "call-1" && tool_id == "records.read"
        ));
        next_request
            .validate()
            .expect("exact continuation request should validate");
        assert_eq!(
            next_plan
                .transfers
                .iter()
                .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
                .count(),
            1
        );

        assert!(matches!(
            fixture.run_service.heartbeat(&fixture.lease).await,
            Err(AiError::Conflict)
        ));
        fixture
            .run_service
            .finish(
                &batch_lease,
                AiRunCompletion::new(AiRunState::Completed, "tool_loop_test", None, None)
                    .expect("test completion should validate"),
            )
            .await
            .expect("renewed tool fence should complete the run");
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let outcome = tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &record.id,
                            record.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                protected_arguments: Some(None),
                                protected_result: Some(None),
                                protected_result_source: Some(None),
                                payload_purged_at: Some(Some(
                                    OffsetDateTime::now_utc().unix_timestamp(),
                                )),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("tool payload should purge transactionally");
        preview_allowed.store(true, Ordering::SeqCst);
        assert!(
            preview_service
                .result_preview(
                    &fixture.principal,
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await
                .expect("purged preview should remain non-disclosing")
                .is_none()
        );
    }

    #[tokio::test]
    async fn stateless_tool_batch_is_checkpointed_and_consumed_without_response_id() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted {
                call_id: "stateless-call-1".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "stateless-call-1".to_owned(),
                arguments: json!({"recordId": "54"}),
            },
            ProviderEvent::Usage {
                input_tokens: 18,
                output_tokens: 5,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ])
        .await;
        let provider_executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let result = provider_executor
            .execute(&fixture.lease, stateless_tool_plan(&fixture))
            .await
            .expect("stateless tool turn should normalize");
        assert_eq!(result.provider_response_id(), None);
        assert!(result.uses_stateless_continuation());

        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
        );
        assert_eq!(
            guard
                .observe_provider_turn(&result)
                .expect("stateless turn should bind"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 0,
                call_count: 1,
            }
        );
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_authorized_tool_result",
            "none",
            "egress-v1",
        )
        .expect("tool-result route should validate");
        let rule_resolver = Arc::new(TestRuleResolver::default());
        let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            rule_resolver.clone(),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        );
        let (rules, provider_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&result], 0);
        let lease = checkpoint_service
            .persist_provider_turn(
                &fixture.lease,
                &result,
                &fixture.scope,
                "stateless-tool-loop",
                &route,
                &rules,
                provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("stateless provider turn should checkpoint");
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        let persisted = tool_service
            .execute_read_only(
                &lease,
                &result,
                AiApplicationToolCallContext::new(
                    0,
                    0,
                    fixture.scope.clone(),
                    "stateless-tool-loop",
                    "stateless-provider-turn-1",
                )
                .expect("tool context should validate"),
                route.clone(),
            )
            .await
            .expect("stateless tool should execute through the resolver");
        guard
            .observe_tool_result(&persisted)
            .expect("tool output should match the stateless turn");
        let continuation = guard
            .continuation()
            .expect("complete stateless batch should continue");
        assert_eq!(
            continuation.checkpoint_value()["continuation"]["type"],
            "stateless_conversation"
        );
        let (_, batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&result], 1);
        let lease = checkpoint_service
            .persist_tool_batch(
                persisted.lease(),
                &result,
                std::slice::from_ref(&persisted),
                &continuation,
                &fixture.scope,
                "stateless-tool-loop",
                &route,
                &rules,
                batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("stateless tool batch should checkpoint");
        let checkpoint_id = lease
            .latest_checkpoint_id()
            .expect("stateless checkpoint should be linked");
        let checkpoint = AiRunCheckpointRecord::find_by_id(&fixture.database, &checkpoint_id)
            .await
            .expect("checkpoint lookup should succeed")
            .expect("checkpoint should exist");
        assert_eq!(checkpoint.provider_response_id, None);
        rule_resolver.fingerprint_version.store(1, Ordering::SeqCst);
        assert!(matches!(
            checkpoint_service.adopt_tool_batch(&lease).await,
            Err(AiError::ReauthorizationFailed)
        ));
        rule_resolver.fingerprint_version.store(0, Ordering::SeqCst);
        let adopted = checkpoint_service
            .adopt_tool_batch(&lease)
            .await
            .expect("stateless batch should validate for adoption")
            .expect("linked stateless batch should be adoptable");
        assert_eq!(adopted.provider_turns(), 1);
        assert_eq!(adopted.total_tool_calls(), 1);
        *rule_resolver.renew_during_adoption.lock().unwrap() = Some(fixture.run_service.clone());
        assert!(matches!(
            checkpoint_service.adopt_tool_batch(&lease).await,
            Err(AiError::Conflict)
        ));
        let lease = rule_resolver.renewed_lease.lock().unwrap().take().unwrap();
        {
            let clock = FixedClock::new(lease.lease_expires_at() - Duration::SECOND);
            let service = OrmAiRunService::new(
                fixture.database.clone(),
                Arc::new(clock.clone()),
                AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                    .unwrap(),
            );
            // Hold the in-memory store's only connection until the lease expires.
            let connection = fixture.database.pool().acquire().await.unwrap();
            let mut consume = std::pin::pin!(service.consume_adoption_checkpoint(
                &lease,
                checkpoint_id,
                "tool_batch_persisted",
            ));
            assert!(futures::poll!(consume.as_mut()).is_pending());
            clock.advance_seconds(1);
            drop(connection);
            assert!(matches!(consume.await, Err(AiError::Conflict)));
            let row = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.latest_checkpoint_id, Some(checkpoint_id));
            assert_eq!(
                row.lease_expires_at,
                Some(lease.lease_expires_at().unix_timestamp())
            );
        }
        let consumed = checkpoint_service
            .consume_before_provider(&lease, checkpoint_id)
            .await
            .expect("the renewed fence should consume the stateless checkpoint");
        assert_eq!(consumed.latest_checkpoint_id(), None);

        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("tool should remain registered");
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let base = plan(&fixture);
        let next = AiProviderCallPlan::new_continuation_with_read_capabilities(
            base.provider_kind,
            ModelRequest {
                model: "mock-model".to_owned(),
                instructions: Vec::new(),
                input: Vec::new(),
                continuation: None,
                continuation_mode: ModelContinuationMode::StatelessReplay,
                tools: mixed_read_definitions(&fixture),
                builtin_tools: Vec::new(),
                maximum_builtin_tool_calls: None,
                reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(100),
            },
            base.budget,
            base.transfers,
            "stateless-continuation",
            continuation,
            fixture.runtime.tool_catalog(),
            &policy,
            &fixture.generated_target_policy,
        )
        .expect("stateless continuation plan should remain exact");
        assert_eq!(
            read_rule_binding_snapshot(&next),
            read_rule_binding_snapshot(&mixed_read_plan(&fixture)),
            "stateless continuation must preserve both exact read capability bindings",
        );
        assert!(matches!(
            next.request.continuation,
            Some(ModelContinuation::StatelessConversation { .. })
        ));
        let exact_final_bytes = next
            .request
            .conservative_provider_egress_bytes(&next.provider_kind)
            .expect("final stateless request should size");
        let requirement = next
            .egress_requirement()
            .expect("sealed requirement should size");
        assert_eq!(requirement.bytes, exact_final_bytes);
        assert_eq!(requirement.tokens, exact_final_bytes);
        assert_eq!(
            next.transfers
                .iter()
                .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
                .expect("inference manifest should exist")
                .estimated_bytes,
            exact_final_bytes,
            "opaque history and tool results must be included before authorization"
        );
        assert_eq!(
            next.transfers
                .iter()
                .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn a_withheld_replayed_result_is_dispatched_as_a_marker_and_never_resent_after_restart() {
        let fixture = fixture_with_event_batches([
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted {
                    call_id: "stateless-history-call-1".to_owned(),
                    tool_id: "records.read".to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: "stateless-history-call-1".to_owned(),
                    arguments: json!({"recordId": "54"}),
                },
                ProviderEvent::Usage {
                    input_tokens: 18,
                    output_tokens: 5,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ],
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted {
                    call_id: "stateless-history-call-2".to_owned(),
                    tool_id: "records.read".to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: "stateless-history-call-2".to_owned(),
                    arguments: json!({"recordId": "55"}),
                },
                ProviderEvent::Usage {
                    input_tokens: 28,
                    output_tokens: 6,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ],
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted {
                    call_id: "stateless-history-call-3".to_owned(),
                    tool_id: "records.read".to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: "stateless-history-call-3".to_owned(),
                    arguments: json!({"recordId": "56"}),
                },
                ProviderEvent::Usage {
                    input_tokens: 38,
                    output_tokens: 7,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ],
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ProviderEvent::Usage {
                    input_tokens: 38,
                    output_tokens: 7,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ],
        ])
        .await;
        let provider_executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_authorized_tool_result",
            "none",
            "egress-v1",
        )
        .expect("tool-result route should validate");
        let checkpoint_service = || {
            OrmAiCoordinatorCheckpointService::new(
                fixture.run_service.clone(),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(AllowAccess),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
                Arc::new(TestRuleResolver::default()),
                Arc::new(SystemClock),
                AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                    .expect("checkpoint limits should validate"),
            )
        };
        let writer = checkpoint_service();
        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
        );

        let first_result = provider_executor
            .execute(&fixture.lease, stateless_tool_plan(&fixture))
            .await
            .expect("first stateless provider turn should normalize");
        assert_eq!(
            guard
                .observe_provider_turn(&first_result)
                .expect("first stateless tool turn should bind"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 0,
                call_count: 1,
            }
        );
        let (rules, first_provider_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&first_result], 0);
        let first_lease = writer
            .persist_provider_turn(
                &fixture.lease,
                &first_result,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                first_provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("first stateless provider turn should checkpoint");
        let first_tool = tool_service
            .execute_read_only(
                &first_lease,
                &first_result,
                AiApplicationToolCallContext::new(
                    0,
                    0,
                    fixture.scope.clone(),
                    "stateless-history",
                    "stateless-history-provider-turn-1",
                )
                .expect("first tool context should validate"),
                route.clone(),
            )
            .await
            .expect("first historical tool should execute through the resolver");
        guard
            .observe_tool_result(&first_tool)
            .expect("first historical output should match");
        let first_continuation = guard
            .continuation()
            .expect("first stateless batch should continue");
        let (_, first_batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&first_result], 1);
        let first_batch_lease = writer
            .persist_tool_batch(
                first_tool.lease(),
                &first_result,
                std::slice::from_ref(&first_tool),
                &first_continuation,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                first_batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("first stateless batch should checkpoint");
        let first_checkpoint_id = first_batch_lease
            .latest_checkpoint_id()
            .expect("first stateless checkpoint should link");
        let first_consumed_lease = writer
            .consume_before_provider(&first_batch_lease, first_checkpoint_id)
            .await
            .expect("first stateless batch should consume exactly once");

        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("tool should remain registered");
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let next_request = ModelRequest {
            model: "mock-model".to_owned(),
            instructions: Vec::new(),
            input: Vec::new(),
            continuation: None,
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: vec![ModelToolDefinition {
                tool_id: descriptor.id.as_str().to_owned(),
                provider_name: "records_read".to_owned(),
                fingerprint: descriptor.fingerprint.clone(),
                description: descriptor.description.clone(),
                parameters: descriptor.argument_schema.clone(),
                strict: true,
                defer_loading: false,
            }],
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        };
        let mut next_base = plan(&fixture);
        next_base.budget.idempotency_key = format!("provider:{}:2", fixture.lease.attempt_id());
        let mut second_plan = AiProviderCallPlan::new_continuation_with_tools(
            next_base.provider_kind,
            next_request,
            next_base.budget,
            next_base.transfers,
            "stateless-history-provider-turn-2",
            first_continuation,
            fixture.runtime.tool_catalog(),
            &policy,
        )
        .expect("second stateless plan should bind historical output");
        second_plan.transfers[0].estimated_bytes = second_plan.request.conservative_egress_bytes();
        let second_result = provider_executor
            .execute(&first_consumed_lease, second_plan)
            .await
            .expect("second stateless provider turn should reauthorize replay");
        assert_eq!(
            guard
                .observe_provider_turn(&second_result)
                .expect("second stateless tool turn should bind"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 1,
                call_count: 1,
            }
        );
        let (_, second_provider_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&first_result, &second_result], 1);
        let second_lease = writer
            .persist_provider_turn(
                &first_consumed_lease,
                &second_result,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                second_provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("second stateless provider turn should checkpoint");
        let second_tool = tool_service
            .execute_read_only(
                &second_lease,
                &second_result,
                AiApplicationToolCallContext::new(
                    1,
                    0,
                    fixture.scope.clone(),
                    "stateless-history",
                    "stateless-history-provider-turn-2",
                )
                .expect("second tool context should validate"),
                route.clone(),
            )
            .await
            .expect("second historical tool should execute through the resolver");
        guard
            .observe_tool_result(&second_tool)
            .expect("second historical output should match");
        let second_continuation = guard
            .continuation()
            .expect("second stateless batch should continue");
        assert_eq!(second_continuation.replay_transfers().len(), 1);
        let (_, second_batch_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&first_result, &second_result], 2);
        let second_batch_lease = writer
            .persist_tool_batch(
                second_tool.lease(),
                &second_result,
                std::slice::from_ref(&second_tool),
                &second_continuation,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                second_batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("second stateless batch should checkpoint full history");
        let second_consumed_lease = writer
            .consume_before_provider(
                &second_batch_lease,
                second_batch_lease
                    .latest_checkpoint_id()
                    .expect("second stateless checkpoint should link"),
            )
            .await
            .expect("second stateless batch should consume");
        let mut third_base = plan(&fixture);
        third_base.budget.idempotency_key = format!("provider:{}:3", fixture.lease.attempt_id());
        let third_request = ModelRequest {
            input: Vec::new(),
            continuation: None,
            ..second_result.request_snapshot.clone()
        };
        let mut third_plan = AiProviderCallPlan::new_continuation_with_tools(
            third_base.provider_kind,
            third_request,
            third_base.budget,
            third_base.transfers,
            "stateless-history-provider-turn-3",
            second_continuation,
            fixture.runtime.tool_catalog(),
            &policy,
        )
        .expect("third stateless plan should bind the replayed history");
        third_plan.transfers[0].estimated_bytes = third_plan.request.conservative_egress_bytes();
        let previous_output = match third_plan.request.continuation.as_ref() {
            Some(ModelContinuation::StatelessConversation { messages, .. }) => messages
                .iter()
                .find_map(|message| match message {
                    ModelConversationMessage::Tool {
                        call_id, output, ..
                    } if call_id == "stateless-history-call-1" => Some(output.clone()),
                    _ => None,
                })
                .expect("the first result is replayed history"),
            _ => panic!("stateless history"),
        };
        let previous_bytes = previous_output.to_string().len();
        let original_transfer = third_plan.transfers[1].clone();
        let bytes_before = third_plan.egress_requirement().expect("egress quote").bytes;
        let budget_before = third_plan.budget.estimate;
        // The coordinator's final admission refused the first result: it is
        // withheld from the replayed history, and the guard follows.
        let before = third_plan.continuation_chain_reference();
        assert_eq!(
            third_plan.withhold_subscription_results(&[crate::AiWithheldSubscriptionResult::new(
                "stateless-history-call-1",
                crate::AiSubscriptionResultRefusal::AuthorityRevoked,
            )]),
            Ok(true)
        );
        guard
            .rebind_withheld_history(before.as_deref(), third_plan.continuation_chain_reference())
            .expect("the guard follows the withheld history");
        let requirement = third_plan
            .egress_requirement()
            .expect("withheld egress quote");
        assert!(requirement.bytes < bytes_before);
        assert_eq!(third_plan.transfers[0].estimated_bytes, requirement.bytes);
        assert_eq!(third_plan.transfers[0].estimated_tokens, requirement.tokens);
        assert_eq!(third_plan.budget.estimate, budget_before);
        assert_eq!(
            third_plan.transfers[1],
            withheld_replay_manifest(
                &original_transfer,
                "stateless-history-call-1",
                "records.read",
                &withheld_subscription_output(
                    crate::AiSubscriptionResultRefusal::AuthorityRevoked,
                    previous_bytes,
                )
                .expect("withheld marker"),
            )
            .expect("replacement transfer")
        );
        assert!(
            third_plan
                .transfers
                .iter()
                .all(|manifest| { !manifest.sources.contains(&original_transfer.sources[0]) })
        );
        let third_result = provider_executor
            .execute(&second_consumed_lease, third_plan)
            .await
            .expect("the real executor dispatches the withheld history");
        let sent = serde_json::to_string(&third_result.request_snapshot).expect("snapshot");
        assert!(
            !sent.contains(&previous_output.to_string()),
            "the withheld payload never reaches the provider"
        );
        let ModelContinuation::StatelessConversation { messages, .. } = third_result
            .request_snapshot
            .continuation
            .as_ref()
            .expect("stateless history was sent")
        else {
            panic!("stateless history");
        };
        let withheld_output = messages
            .iter()
            .find_map(|message| match message {
                ModelConversationMessage::Tool {
                    call_id, output, ..
                } if call_id == "stateless-history-call-1" => Some(output.clone()),
                _ => None,
            })
            .expect("the history entry stays");
        assert_eq!(
            Some(withheld_output),
            withheld_subscription_output(
                crate::AiSubscriptionResultRefusal::AuthorityRevoked,
                previous_bytes,
            )
        );
        assert_eq!(
            guard
                .observe_provider_turn(&third_result)
                .expect("the third turn chains from the withheld history"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 2,
                call_count: 1,
            }
        );
        // A restarted adopter must accept the marker and preserve it in
        // the continuation without restoring the original result.
        let (_, third_provider_rule_usage) = test_rule_checkpoint(
            &fixture.scope,
            &[&first_result, &second_result, &third_result],
            2,
        );
        let third_lease = writer
            .persist_provider_turn(
                &second_consumed_lease,
                &third_result,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                third_provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("third stateless provider turn should checkpoint");
        let third_tool = tool_service
            .execute_read_only(
                &third_lease,
                &third_result,
                AiApplicationToolCallContext::new(
                    2,
                    0,
                    fixture.scope.clone(),
                    "stateless-history",
                    "stateless-history-provider-turn-3",
                )
                .expect("third tool context should validate"),
                route.clone(),
            )
            .await
            .expect("third tool should execute");
        guard
            .observe_tool_result(&third_tool)
            .expect("third output should match");
        let third_continuation = guard
            .continuation()
            .expect("third stateless batch should continue");
        assert!(
            !serde_json::to_string(&third_continuation.checkpoint_value())
                .expect("checkpoint")
                .contains(&previous_output.to_string()),
            "the persisted continuation keeps the marker, not the payload"
        );
        let (_, third_batch_rule_usage) = test_rule_checkpoint(
            &fixture.scope,
            &[&first_result, &second_result, &third_result],
            3,
        );
        let third_batch_lease = writer
            .persist_tool_batch(
                third_tool.lease(),
                &third_result,
                std::slice::from_ref(&third_tool),
                &third_continuation,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                third_batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("third stateless batch should checkpoint");
        let restarted = checkpoint_service();
        let adopted = restarted
            .adopt_tool_batch(&third_batch_lease)
            .await
            .expect("the restarted adopter validates the marker")
            .expect("linked stateless history");
        assert_eq!(
            adopted.continuation().checkpoint_value(),
            third_continuation.checkpoint_value()
        );

        let consumed = restarted
            .consume_before_provider(&third_batch_lease, adopted.checkpoint_id())
            .await
            .expect("restarted adopter consumes the checkpoint");
        let mut fourth_base = plan(&fixture);
        fourth_base.budget.idempotency_key = format!("provider:{}:4", fixture.lease.attempt_id());
        let fourth = AiProviderCallPlan::new_continuation_with_tools(
            fourth_base.provider_kind,
            ModelRequest {
                input: Vec::new(),
                continuation: None,
                ..third_result.request_snapshot.clone()
            },
            fourth_base.budget,
            fourth_base.transfers,
            "stateless-history-provider-turn-4",
            adopted.continuation().clone(),
            fixture.runtime.tool_catalog(),
            &policy,
        )
        .expect("the marker is usable on the next turn");
        let result = provider_executor
            .execute(&consumed, fourth)
            .await
            .expect("the restarted replay dispatches");
        let sent = serde_json::to_string(&result.request_snapshot).expect("request");
        assert!(!sent.contains(&previous_output.to_string()));
        assert_eq!(fixture.mock.request_count(), 4);
    }

    #[tokio::test]
    async fn revoked_brokered_wait_replays_a_marker_across_checkpoint_recovery() {
        use crate::orm_subscription_waits::BrokeredReplayFixture;

        let tool_events = |call_id: &str, tool_id: &str, arguments| {
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted {
                    call_id: call_id.to_owned(),
                    tool_id: tool_id.to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: call_id.to_owned(),
                    arguments,
                },
                ProviderEvent::Usage {
                    input_tokens: 18,
                    output_tokens: 5,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ]
        };
        let fixture = fixture_with_event_batches([
            tool_events("before-recovery", "records.read", json!({"recordId": "55"})),
            tool_events("after-recovery", "records.read", json!({"recordId": "56"})),
        ])
        .await;
        let rules = test_rules(fixture.scope.clone());
        let initial_rules =
            AiAgentRuleResolution::new(rules.clone(), OffsetDateTime::now_utc()).unwrap();
        let wait = BrokeredReplayFixture::new(
            fixture.database.clone(),
            fixture.principal.clone(),
            fixture.scope.clone(),
            rules.clone(),
            fixture.audit.clone(),
        )
        .await;
        let writer = Arc::new(OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30)).unwrap(),
        ));
        let adopter = AiSubscriptionCheckpointAdopter::new(wait.waits.clone(), writer.clone());
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
        );
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .unwrap(),
        );
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_authorized_tool_result",
            "none",
            "egress-v1",
        )
        .unwrap();
        let loop_limits = AiAgentLoopLimits::new(4, 4).unwrap();
        let correlation = "brokered-wait-replay";
        let wait_call = "brokered-wait-call";
        let catalog = fixture.runtime.tool_catalog();
        let descriptor = catalog
            .descriptor(&AiToolId::parse("records.read").unwrap())
            .unwrap();
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let mut initial = stateless_tool_plan(&fixture);
        let (delivery, arguments) = wait
            .load(
                &fixture.lease,
                initial.provider_kind.clone(),
                &initial.request.model,
                initial.request.tools.clone(),
            )
            .await;
        fixture.mock.prepend_event_batch(tool_events(
            wait_call,
            AI_CAPABILITY_EXECUTE_TOOL_ID,
            arguments,
        ));
        let surface = delivery.current_surface();
        initial.request.tools = delivery.current_tools();
        initial.transfers[0].estimated_bytes = initial.request.conservative_egress_bytes();
        let initial = AiProviderCallPlan::new_with_capability_surface(
            initial.provider_kind,
            initial.request,
            initial.budget,
            initial.transfers,
            correlation,
            &surface,
            catalog,
            &policy,
            &fixture.generated_target_policy,
        )
        .unwrap();
        let first = executor
            .execute(&fixture.lease, initial)
            .await
            .expect("provider requests a brokered wait");
        let first_usage = AiRuleRunUsage::default()
            .accept_provider_with_web_searches(first.usage(), 0, &initial_rules)
            .unwrap();
        let parked_from = writer
            .persist_provider_turn(
                &fixture.lease,
                &first,
                &fixture.scope,
                correlation,
                &route,
                &rules,
                first_usage,
                1,
                1,
            )
            .await
            .expect("the registration turn is checkpointed");
        let context = AiSubscriptionWaitRegistrationContext::new(
            fixture.scope.clone(),
            correlation,
            route.clone(),
            initial_rules.clone(),
            first_usage.accept_tool_calls(1, &initial_rules).unwrap(),
            1,
            1,
        )
        .unwrap()
        .with_capability_delivery(delivery);
        wait.waits
            .register_wait(&parked_from, &first, context)
            .await
            .expect("the wait parks");
        assert_eq!(
            AiRunRecord::find_by_id(&fixture.database, &parked_from.run_id().0)
                .await
                .unwrap()
                .unwrap()
                .state,
            AiRunState::WaitingSubscription.as_str()
        );
        wait.queue_event().await;
        let delivery_claim = fixture
            .run_service
            .claim_next("wait-delivery")
            .await
            .unwrap()
            .unwrap();
        let mut lease = fixture.run_service.start(&delivery_claim).await.unwrap();
        assert!(lease.lease_generation() > parked_from.lease_generation());

        let mut delivered_output = None;
        let mut delivered_turn_budget = None;
        for turn in 2..=3 {
            let adopted = adopter
                .adopt_tool_batch(&lease)
                .await
                .expect("the batch adopts")
                .unwrap();
            assert_eq!(adopted.provider_turns(), turn - 1);
            let reference = adopted.continuation().chain_reference().unwrap();
            let mut guard = AiAgentLoopGuard::resume_after_tool_batch(
                &lease,
                loop_limits,
                adopted.provider_turns(),
                adopted.total_tool_calls(),
                &reference,
            )
            .unwrap();
            lease = adopter
                .consume_before_provider(&lease, adopted.checkpoint_id())
                .await
                .unwrap();
            let mut base = stateless_tool_plan(&fixture);
            base.budget.attempt_id = lease.attempt_id();
            base.budget.lease_generation = lease.lease_generation();
            base.budget.idempotency_key = format!("provider:{}:{turn}", lease.attempt_id());
            base.request.input.clear();
            base.request.instructions.clear();
            base.request.tools = surface.tools().to_vec();
            let mut plan = AiProviderCallPlan::new_continuation_with_capability_surface(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                correlation,
                adopted.continuation().clone(),
                &surface,
                catalog,
                &policy,
                &fixture.generated_target_policy,
            )
            .expect("the current surface contains all historical tool definitions");
            let withheld = adopter.admit_subscription_results(&lease).await.unwrap();
            if turn == 2 {
                assert!(withheld.is_empty());
                let ModelInputBlock::ToolResult { output, .. } = &plan.request.input[0] else {
                    panic!("the wait result is delivered on its resumed attempt");
                };
                delivered_output = Some(output.clone());
            } else {
                assert_eq!(
                    withheld,
                    vec![AiWithheldSubscriptionResult::new(
                        wait_call,
                        AiSubscriptionResultRefusal::AuthorityRevoked,
                    )]
                );
                let before = plan.continuation_chain_reference();
                assert_eq!(plan.withhold_subscription_results(&withheld), Ok(true));
                guard
                    .rebind_withheld_history(before.as_deref(), plan.continuation_chain_reference())
                    .unwrap();
            }
            let result = executor
                .execute(&lease, plan)
                .await
                .expect("the real provider executor dispatches");
            if turn == 2 {
                delivered_turn_budget = Some(result.budget_reservation_id().0);
            } else {
                let Some(ModelContinuation::StatelessConversation { messages, .. }) =
                    &result.request_snapshot.continuation
                else {
                    panic!("stateless replay")
                };
                let old = delivered_output.as_ref().unwrap();
                assert!(messages.iter().any(|message| matches!(message,
                    ModelConversationMessage::Tool { call_id, tool_id, output, .. }
                    if call_id == wait_call && tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID
                        && Some(output.clone()) == withheld_subscription_output(
                            AiSubscriptionResultRefusal::AuthorityRevoked, old.to_string().len(),
                        ) && output != old
                )));
            }
            assert_eq!(
                guard.observe_provider_turn(&result).unwrap(),
                AiAgentLoopTurn::ToolCalls {
                    provider_turn_index: turn - 1,
                    call_count: 1,
                }
            );
            let resolution =
                AiAgentRuleResolution::new(rules.clone(), OffsetDateTime::now_utc()).unwrap();
            let provider_usage = adopted
                .rule_usage()
                .accept_provider_with_web_searches(result.usage(), 0, &resolution)
                .unwrap();
            let provider_lease = writer
                .persist_provider_turn(
                    &lease,
                    &result,
                    &fixture.scope,
                    correlation,
                    &route,
                    &rules,
                    provider_usage,
                    turn,
                    turn,
                )
                .await
                .unwrap();
            let tool = tool_service
                .execute_read_only(
                    &provider_lease,
                    &result,
                    AiApplicationToolCallContext::new(
                        turn - 1,
                        0,
                        fixture.scope.clone(),
                        correlation,
                        "ordinary-tool",
                    )
                    .unwrap(),
                    route.clone(),
                )
                .await
                .expect("the ordinary read completes through the resolver");
            guard.observe_tool_result(&tool).unwrap();
            let continuation = guard.continuation().unwrap();
            let batch_usage = provider_usage.accept_tool_calls(1, &resolution).unwrap();
            let batch = writer
                .persist_tool_batch(
                    tool.lease(),
                    &result,
                    std::slice::from_ref(&tool),
                    &continuation,
                    &fixture.scope,
                    correlation,
                    &route,
                    &rules,
                    batch_usage,
                    turn,
                    turn,
                )
                .await
                .expect("the batch is persisted by its current attempt");
            if turn == 2 {
                wait.revoke();
            }
            lease = recover_brokered_replay_batch(&fixture, &batch).await;
        }

        let adopted = adopter
            .adopt_tool_batch(&lease)
            .await
            .expect("the fresh attempt accepts history from all three fences")
            .unwrap();
        assert_eq!(adopted.provider_turns(), 3);
        assert_eq!(adopted.total_tool_calls(), 3);
        assert!(matches!(
            replay_tool_source(&adopted.continuation().replay_transfers()[0]),
            Some((ReplayToolSource::Subscription(_), Some(_)))
        ));
        assert_eq!(fixture.mock.request_count(), 3);

        // The retained budget still names the original generation. A
        // different attempt in the same run cannot vouch for that turn.
        let budget_id = delivered_turn_budget.unwrap();
        let incorrect_attempt = lease.attempt_id();
        fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let budget = tx
                        .find_by_id::<AiBudgetReservationRecord>(&budget_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    assert!(matches!(
                        tx.compare_and_swap::<AiBudgetReservationRecord>(
                            &budget.id,
                            budget.row_version,
                            AiBudgetReservationRecordWhereInput::default(),
                            UpdateAiBudgetReservationRecordInput {
                                attempt_id: Some(incorrect_attempt),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?,
                        ConditionalUpdateOutcome::Updated(_)
                    ));
                    Ok(())
                })
            })
            .await
            .unwrap();
        assert!(matches!(
            adopter.adopt_tool_batch(&lease).await,
            Err(AiError::Conflict)
        ));
    }

    async fn recover_brokered_replay_batch(fixture: &Fixture, batch: &AiRunLease) -> AiRunLease {
        let run_id = batch.run_id().0;
        fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let run = tx
                        .find_by_id::<AiRunRecord>(&run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    assert!(matches!(
                        tx.compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            AiRunRecordWhereInput::default(),
                            UpdateAiRunRecordInput {
                                lease_expires_at: Some(Some(0)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?,
                        ConditionalUpdateOutcome::Updated(_)
                    ));
                    Ok(())
                })
            })
            .await
            .unwrap();
        let recovery = fixture.run_service.recover_expired_leases().await.unwrap();
        assert_eq!(recovery.checkpoint_requeued, 1);
        assert_eq!(recovery.recovery_required, 0);
        let lease = fixture
            .run_service
            .claim_next("checkpoint-recovery-worker")
            .await
            .unwrap()
            .unwrap();
        assert!(lease.lease_generation() > batch.lease_generation());
        assert_ne!(lease.attempt_id(), batch.attempt_id());
        fixture.run_service.start(&lease).await.unwrap()
    }

    #[tokio::test]
    async fn stateless_checkpoint_adoption_validates_every_historical_tool_turn() {
        let fixture = fixture_with_event_batches([
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted {
                    call_id: "stateless-history-call-1".to_owned(),
                    tool_id: "records.read".to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: "stateless-history-call-1".to_owned(),
                    arguments: json!({"recordId": "54"}),
                },
                ProviderEvent::Usage {
                    input_tokens: 18,
                    output_tokens: 5,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ],
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted {
                    call_id: "stateless-history-call-2".to_owned(),
                    tool_id: "records.read".to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: "stateless-history-call-2".to_owned(),
                    arguments: json!({"recordId": "55"}),
                },
                ProviderEvent::Usage {
                    input_tokens: 28,
                    output_tokens: 6,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ],
        ])
        .await;
        let provider_executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let tool_service = OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_authorized_tool_result",
            "none",
            "egress-v1",
        )
        .expect("tool-result route should validate");
        let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        );
        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
        );

        let first_result = provider_executor
            .execute(&fixture.lease, stateless_tool_plan(&fixture))
            .await
            .expect("first stateless provider turn should normalize");
        assert_eq!(
            guard
                .observe_provider_turn(&first_result)
                .expect("first stateless tool turn should bind"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 0,
                call_count: 1,
            }
        );
        let (rules, first_provider_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&first_result], 0);
        let first_lease = checkpoint_service
            .persist_provider_turn(
                &fixture.lease,
                &first_result,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                first_provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("first stateless provider turn should checkpoint");
        let first_tool = tool_service
            .execute_read_only(
                &first_lease,
                &first_result,
                AiApplicationToolCallContext::new(
                    0,
                    0,
                    fixture.scope.clone(),
                    "stateless-history",
                    "stateless-history-provider-turn-1",
                )
                .expect("first tool context should validate"),
                route.clone(),
            )
            .await
            .expect("first historical tool should execute through the resolver");
        guard
            .observe_tool_result(&first_tool)
            .expect("first historical output should match");
        let first_continuation = guard
            .continuation()
            .expect("first stateless batch should continue");
        let (_, first_batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&first_result], 1);
        let first_batch_lease = checkpoint_service
            .persist_tool_batch(
                first_tool.lease(),
                &first_result,
                std::slice::from_ref(&first_tool),
                &first_continuation,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                first_batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("first stateless batch should checkpoint");
        let first_checkpoint_id = first_batch_lease
            .latest_checkpoint_id()
            .expect("first stateless checkpoint should link");
        let first_consumed_lease = checkpoint_service
            .consume_before_provider(&first_batch_lease, first_checkpoint_id)
            .await
            .expect("first stateless batch should consume exactly once");

        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
            .expect("tool should remain registered");
        let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
        policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        let next_request = ModelRequest {
            model: "mock-model".to_owned(),
            instructions: Vec::new(),
            input: Vec::new(),
            continuation: None,
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: vec![ModelToolDefinition {
                tool_id: descriptor.id.as_str().to_owned(),
                provider_name: "records_read".to_owned(),
                fingerprint: descriptor.fingerprint.clone(),
                description: descriptor.description.clone(),
                parameters: descriptor.argument_schema.clone(),
                strict: true,
                defer_loading: false,
            }],
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        };
        let mut next_base = plan(&fixture);
        next_base.budget.idempotency_key = format!("provider:{}:2", fixture.lease.attempt_id());
        let mut second_plan = AiProviderCallPlan::new_continuation_with_tools(
            next_base.provider_kind,
            next_request,
            next_base.budget,
            next_base.transfers,
            "stateless-history-provider-turn-2",
            first_continuation,
            fixture.runtime.tool_catalog(),
            &policy,
        )
        .expect("second stateless plan should bind historical output");
        second_plan.transfers[0].estimated_bytes = second_plan.request.conservative_egress_bytes();
        let second_result = provider_executor
            .execute(&first_consumed_lease, second_plan)
            .await
            .expect("second stateless provider turn should reauthorize replay");
        assert_eq!(
            guard
                .observe_provider_turn(&second_result)
                .expect("second stateless tool turn should bind"),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: 1,
                call_count: 1,
            }
        );
        let (_, second_provider_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&first_result, &second_result], 1);
        let second_lease = checkpoint_service
            .persist_provider_turn(
                &first_consumed_lease,
                &second_result,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                second_provider_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("second stateless provider turn should checkpoint");
        let second_tool = tool_service
            .execute_read_only(
                &second_lease,
                &second_result,
                AiApplicationToolCallContext::new(
                    1,
                    0,
                    fixture.scope.clone(),
                    "stateless-history",
                    "stateless-history-provider-turn-2",
                )
                .expect("second tool context should validate"),
                route.clone(),
            )
            .await
            .expect("second historical tool should execute through the resolver");
        guard
            .observe_tool_result(&second_tool)
            .expect("second historical output should match");
        let second_continuation = guard
            .continuation()
            .expect("second stateless batch should continue");
        assert_eq!(second_continuation.replay_transfers().len(), 1);
        let (_, second_batch_rule_usage) =
            test_rule_checkpoint(&fixture.scope, &[&first_result, &second_result], 2);
        let second_batch_lease = checkpoint_service
            .persist_tool_batch(
                second_tool.lease(),
                &second_result,
                std::slice::from_ref(&second_tool),
                &second_continuation,
                &fixture.scope,
                "stateless-history",
                &route,
                &rules,
                second_batch_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("second stateless batch should checkpoint full history");
        let adopted = checkpoint_service
            .adopt_tool_batch(&second_batch_lease)
            .await
            .expect("every protected historical binding should validate")
            .expect("complete stateless history should be adoptable");
        assert_eq!(adopted.provider_turns(), 2);
        assert_eq!(adopted.total_tool_calls(), 2);
        fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let run = tx
                        .find_by_id::<AiRunRecord>(&second_batch_lease.run_id().0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            AiRunRecordWhereInput::default(),
                            UpdateAiRunRecordInput {
                                lease_expires_at: Some(Some(0)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("generated ORM should expire the recovery fixture");
        let recovery = fixture
            .run_service
            .recover_expired_leases()
            .await
            .expect("stateless checkpoint should reconcile");
        assert_eq!(recovery.checkpoint_requeued, 1);
        assert_eq!(recovery.recovery_required, 0);
        let replacement = fixture
            .run_service
            .claim_next("stateless-history-adopter")
            .await
            .expect("replacement claim should succeed")
            .expect("stateless checkpoint should be immediately eligible");
        assert_eq!(replacement.lease_generation(), 2);
        assert!(matches!(
            checkpoint_service.adopt_tool_batch(&replacement).await,
            Err(AiError::Conflict)
        ));
        let replacement = fixture.run_service.start(&replacement).await.unwrap();
        let restored = checkpoint_service
            .adopt_tool_batch(&replacement)
            .await
            .expect("new fence should revalidate all stateless history")
            .expect("restored stateless checkpoint should be adoptable");
        assert_eq!(restored.provider_turns(), 2);
        assert_eq!(restored.total_tool_calls(), 2);
        fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let call = tx
                        .find_by_id::<AiToolCallRecord>(&first_tool.id().0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let outcome = tx
                        .compare_and_swap::<AiToolCallRecord>(
                            &call.id,
                            call.row_version,
                            AiToolCallRecordWhereInput::default(),
                            UpdateAiToolCallRecordInput {
                                result_egress_manifest_hash: Some(Some("0".repeat(64))),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("generated ORM should mutate the adversarial fixture");
        assert!(matches!(
            checkpoint_service.adopt_tool_batch(&replacement).await,
            Err(AiError::Conflict)
        ));
        assert_eq!(fixture.mock.request_count(), 2);
    }

    #[tokio::test]
    async fn supervised_mutation_requires_preview_approval_and_fresh_resolver_authorization() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("supervised-response-1".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "supervised-call-1".to_owned(),
                tool_id: "records.update".to_owned(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "supervised-call-1".to_owned(),
                delta: "{\"recordId\":\"54\"}".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "supervised-call-1".to_owned(),
                arguments: json!({"recordId": "54"}),
            },
            ProviderEvent::Usage {
                input_tokens: 20,
                output_tokens: 8,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("supervised-response-1".to_owned()),
            },
        ])
        .await;
        let provider_executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let provider_plan = supervised_tool_plan(&fixture);
        let rule_resolution = AiAgentRuleResolution::new(
            test_rules(fixture.scope.clone()),
            OffsetDateTime::now_utc(),
        )
        .expect("supervised rules should resolve");
        assert!(matches!(
            plan(&fixture).project_supervised_rule_usage(
                &rule_resolution,
                AiRuleRunUsage::default(),
                false,
            ),
            Err(AiError::Forbidden)
        ));
        assert!(matches!(
            provider_plan.project_rule_usage(&rule_resolution, AiRuleRunUsage::default(), false,),
            Err(AiError::Forbidden)
        ));
        provider_plan
            .project_supervised_rule_usage(&rule_resolution, AiRuleRunUsage::default(), false)
            .expect("supervised plan should fit exact current rules");
        let provider_result = provider_executor
            .execute(&fixture.lease, provider_plan)
            .await
            .expect("supervised provider call should normalize");
        let approval_service = OrmAiApprovalService::new(
            fixture.database.clone(),
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowApprovals),
            Arc::new(fixture.runtime.tool_catalog().clone()),
            agql_auth::RecentMfaPolicy {
                maximum_age: Duration::minutes(5),
                clock_skew: Duration::seconds(30),
                allowed_amr: Vec::new(),
                allowed_acr: Vec::new(),
                required_amr: Vec::new(),
                required_context: None,
                match_mode: agql_auth::AssuranceMatchMode::All,
            },
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
        );
        let service = OrmAiConsequentialToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            approval_service.clone(),
            Arc::new(PreviewBuilder),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        );
        let context = AiApplicationToolCallContext::new(
            0,
            0,
            fixture.scope.clone(),
            "supervised-tool-test",
            provider_result.budget_reservation_id().0.to_string(),
        )
        .expect("supervised context should validate");
        let supervised_descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
            .expect("supervised descriptor should exist");
        let supervised_contract = supervised_descriptor
            .graphql_contract
            .clone()
            .expect("supervised descriptor should bind GraphQL");
        let direct_request = ToolGraphqlRequest {
            document: supervised_descriptor.document.clone(),
            operation_name: supervised_contract.operation_name.clone(),
            contract: supervised_contract,
            variables: json!({"recordId": "54"}),
            invocation: GraphqlInvocationContext {
                run_id: fixture.lease.run_id(),
                tool_call_id: AiToolCallId::new(),
                scope: fixture.scope.clone(),
                correlation_id: "approval-bypass-test".to_owned(),
                causation_id: "approval-bypass-test".to_owned(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        assert!(matches!(
            fixture
                .runtime
                .execute_tool(
                    fixture.lease.principal_reference(),
                    &supervised_descriptor.id,
                    direct_request,
                )
                .await,
            Err(AiError::Forbidden)
        ));
        let requested = service
            .request_approval(
                &fixture.lease,
                &provider_result,
                context,
                OffsetDateTime::now_utc() + Duration::minutes(5),
                false,
            )
            .await
            .expect("supervised call should park for approval");
        let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        assert_eq!(pending.state, "pending");
        assert!(
            AiSessionEventRecord::query(fixture.database.pool())
                .filter(AiSessionEventRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(fixture.lease.session_id().0),
                        ..Default::default()
                    }),
                    event_type: Some(graphql_orm::graphql::filters::StringFilter {
                        eq: Some("application_tool_started".to_owned()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .limit(1)
                .fetch_all()
                .await
                .expect("staged tool lifecycle should be queryable")
                .is_empty(),
            "approval staging must not claim that execution started"
        );
        let decided = approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: requested.approval_id().0,
                    decision: AiApprovalDecision::Approve,
                    expected_version: pending.row_version,
                },
            )
            .await
            .expect("human approval should persist");
        assert_eq!(decided.state, "approved");
        fixture.tool_policy_version.store(2, Ordering::SeqCst);
        let stale_policy_route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_supervised_tool_result",
            "none",
            "egress-v1",
        )
        .expect("stale-policy route should validate");
        assert!(matches!(
            service
                .execute_approved(
                    requested.lease(),
                    requested.approval_id(),
                    requested.tool_call_id(),
                    stale_policy_route,
                )
                .await,
            Err(AiError::Forbidden)
        ));
        let still_approved =
            AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
                .await
                .expect("approval lookup should succeed")
                .expect("approval should remain present");
        assert_eq!(still_approved.state, "approved");
        fixture.tool_policy_version.store(1, Ordering::SeqCst);
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_supervised_tool_result",
            "none",
            "egress-v1",
        )
        .expect("supervised result route should validate");
        let outcome = service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                route,
            )
            .await
            .expect("approved mutation should execute and persist");
        let persisted = outcome
            .persisted()
            .expect("unambiguous resolver result should persist");
        assert_eq!(persisted.state(), AiApplicationToolCallState::Completed);
        assert!(persisted.model_input().is_some());
        let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
            .await
            .expect("tool call lookup should succeed")
            .expect("tool call should exist");
        assert_eq!(call.state, "completed");
        assert_eq!(
            call.authorization_policy_version.as_deref(),
            Some("tool-policy-v1")
        );
        assert_eq!(
            call.provider_kind.as_deref(),
            Some(ProviderKind::OpenAiCompatible.as_str())
        );
        assert_eq!(call.provider_model.as_deref(), Some("mock-model"));
        assert_eq!(call.correlation_id.as_deref(), Some("supervised-tool-test"));
        let lifecycle_events = AiSessionEventRecord::query(fixture.database.pool())
            .filter(AiSessionEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(fixture.lease.session_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(100)
            .fetch_all()
            .await
            .expect("supervised lifecycle should load");
        let started = lifecycle_events
            .iter()
            .filter(|event| event.event_type == "application_tool_started")
            .collect::<Vec<_>>();
        let completed = lifecycle_events
            .iter()
            .filter(|event| event.event_type == "application_tool_completed")
            .collect::<Vec<_>>();
        assert_eq!(started.len(), 1);
        assert_eq!(completed.len(), 1);
        assert!(started[0].sequence < completed[0].sequence);
        let consumed = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should remain auditable");
        assert_eq!(consumed.state, "consumed");
        assert_eq!(consumed.consumed_uses, 1);
        let replay_route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_supervised_tool_result",
            "none",
            "egress-v1",
        )
        .expect("replay route should validate");
        assert!(matches!(
            service
                .execute_approved(
                    requested.lease(),
                    requested.approval_id(),
                    requested.tool_call_id(),
                    replay_route,
                )
                .await,
            Err(AiError::Conflict)
        ));

        fixture
            .run_service
            .finish(
                persisted.lease(),
                AiRunCompletion::new(AiRunState::Completed, "supervised_test", None, None)
                    .expect("test completion should validate"),
            )
            .await
            .expect("renewed supervised fence should complete the run");
    }

    #[tokio::test]
    async fn approved_wait_reopens_exact_provider_turn_and_checkpoints_mutation_continuation() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("supervised-resume-response".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "supervised-resume-call".to_owned(),
                tool_id: "records.update".to_owned(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "supervised-resume-call".to_owned(),
                delta: "{\"recordId\":\"56\"}".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "supervised-resume-call".to_owned(),
                arguments: json!({"recordId": "56"}),
            },
            ProviderEvent::Usage {
                input_tokens: 20,
                output_tokens: 8,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("supervised-resume-response".to_owned()),
            },
        ])
        .await;
        let provider_executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let provider_result = provider_executor
            .execute(&fixture.lease, supervised_tool_plan(&fixture))
            .await
            .expect("supervised provider call should normalize");
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_supervised_tool_result",
            "none",
            "egress-v1",
        )
        .expect("supervised result route should validate");
        let rule_resolver = Arc::new(TestRuleResolver::default());
        let checkpoint_service = Arc::new(OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            rule_resolver,
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::minutes(5))
                .expect("checkpoint limits should validate"),
        ));
        let mut guard = AiAgentLoopGuard::new(
            &fixture.lease,
            AiAgentLoopLimits::new(4, 4).expect("loop limits should validate"),
        );
        assert!(matches!(
            guard
                .observe_provider_turn(&provider_result)
                .expect("provider turn should bind"),
            AiAgentLoopTurn::ToolCalls { call_count: 1, .. }
        ));
        let (rules, usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
        let checkpointed = checkpoint_service
            .persist_provider_turn(
                &fixture.lease,
                &provider_result,
                &fixture.scope,
                "supervised-resume-test",
                &route,
                &rules,
                usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("provider turn should be protected before approval parking");
        let approval_service = OrmAiApprovalService::new(
            fixture.database.clone(),
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowApprovals),
            Arc::new(fixture.runtime.tool_catalog().clone()),
            agql_auth::RecentMfaPolicy {
                maximum_age: Duration::minutes(5),
                clock_skew: Duration::seconds(30),
                allowed_amr: Vec::new(),
                allowed_acr: Vec::new(),
                required_amr: Vec::new(),
                required_context: None,
                match_mode: agql_auth::AssuranceMatchMode::All,
            },
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(SystemClock),
        );
        let consequential = Arc::new(OrmAiConsequentialToolCallService::new(
            fixture.run_service.clone(),
            fixture.runtime.clone(),
            approval_service.clone(),
            Arc::new(PreviewBuilder),
            fixture.audit.clone(),
            Arc::new(SystemClock),
            AiApplicationToolCallLimits::new(
                8_192,
                16_384,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("test tool limits should validate"),
        ));
        let context = AiApplicationToolCallContext::new(
            0,
            0,
            fixture.scope.clone(),
            "supervised-resume-test",
            provider_result.budget_reservation_id().0.to_string(),
        )
        .expect("supervised context should validate");
        let requested = consequential
            .request_approval(
                &checkpointed,
                &provider_result,
                context,
                OffsetDateTime::now_utc() + Duration::minutes(5),
                false,
            )
            .await
            .expect("supervised call should park for approval");
        let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: requested.approval_id().0,
                    decision: AiApprovalDecision::Approve,
                    expected_version: pending.row_version,
                },
            )
            .await
            .expect("human approval should persist");
        let claimed = fixture
            .run_service
            .claim_next_approved("supervised-resume-worker")
            .await
            .expect("approved-wait claim should stay safe")
            .expect("approved wait should be claimable");
        let resume = OrmAiSupervisedResumeService::new(
            fixture.run_service.clone(),
            checkpoint_service.clone(),
            consequential,
        );
        let outcome = resume
            .execute_claimed(&claimed)
            .await
            .expect("approved mutation and continuation should complete");
        let protected = outcome
            .checkpointed()
            .expect("continuation should be durably protected");
        assert_eq!(outcome.tool_call_id(), requested.tool_call_id());
        assert_eq!(protected.provider_turns(), 1);
        assert_eq!(protected.total_tool_calls(), 1);
        assert_eq!(protected.rule_usage().provider_calls(), 1);
        assert_eq!(protected.rule_usage().steps(), 2);
        assert_eq!(protected.lease().state(), AiRunState::Running);
        assert_eq!(fixture.mock.request_count(), 1);
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(&fixture.database, &protected.checkpoint_id())
                .await
                .expect("supervised checkpoint lookup should succeed")
                .expect("supervised checkpoint should exist");
        assert_eq!(
            checkpoint.checkpoint_kind,
            "supervised_tool_batch_persisted"
        );
        let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
            .await
            .expect("supervised tool lookup should succeed")
            .expect("supervised tool should remain durable");
        let swapped_checkpoint_id = Uuid::new_v4();
        let swapped_state = json!({"test": "write-cannot-be-read-only"});
        let swapped_hash = coordinator_checkpoint_hash(
            protected.lease().run_id(),
            protected.lease().attempt_id(),
            protected.lease().lease_generation(),
            swapped_checkpoint_id,
            "tool_batch_persisted",
            call.provider_kind
                .as_deref()
                .expect("provider kind should bind"),
            call.provider_model
                .as_deref()
                .expect("provider model should bind"),
            call.provider_response_id.as_deref(),
            call.budget_reservation_id
                .expect("provider budget should bind"),
            &swapped_state,
        )
        .expect("test checkpoint hash should build");
        assert!(matches!(
            fixture
                .run_service
                .append_coordinator_checkpoint(
                    protected.lease(),
                    PreparedCoordinatorCheckpoint {
                        native_binding: None,
                        id: swapped_checkpoint_id,
                        checkpoint_kind: "tool_batch_persisted".to_owned(),
                        provider_kind: call
                            .provider_kind
                            .clone()
                            .expect("provider kind should bind"),
                        provider_model: call
                            .provider_model
                            .clone()
                            .expect("provider model should bind"),
                        provider_response_id: call.provider_response_id.clone(),
                        retained_response_profile: None,
                        budget_reservation_id: call
                            .budget_reservation_id
                            .expect("provider budget should bind"),
                        protected_state: swapped_state,
                        checkpoint_hash: swapped_hash,
                        completed_tools: vec![PreparedCoordinatorCheckpointTool {
                            id: call.id,
                            provider_call_id: call.provider_call_id.clone(),
                            tool_id: call.tool_id.clone(),
                            result_egress_manifest_hash: call
                                .result_egress_manifest_hash
                                .clone()
                                .expect("result manifest should bind"),
                        }],
                    },
                )
                .await,
            Err(AiError::Conflict)
        ));
        assert!(matches!(
            checkpoint_service.adopt_tool_batch(protected.lease()).await,
            Err(AiError::Conflict)
        ));
        let run_id = protected.lease().run_id();
        fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let run = tx
                        .find_by_id::<AiRunRecord>(&run_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            AiRunRecordWhereInput::default(),
                            UpdateAiRunRecordInput {
                                lease_expires_at: Some(Some(0)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("generated ORM should expire the supervised checkpoint fixture");
        let recovery = fixture
            .run_service
            .recover_expired_leases()
            .await
            .expect("supervised checkpoint recovery should requeue exact evidence");
        assert_eq!(recovery.recovery_required, 0);
        assert_eq!(recovery.checkpoint_requeued, 1);
        let replacement = fixture
            .run_service
            .claim_next("supervised-checkpoint-adopter")
            .await
            .expect("replacement supervised claim should succeed")
            .expect("checkpointed mutation should be immediately eligible");
        assert_eq!(
            replacement.lease_generation(),
            protected.lease().lease_generation() + 1
        );
        let running = fixture
            .run_service
            .start(&replacement)
            .await
            .expect("replacement supervised claim should start");
        let adopted = checkpoint_service
            .adopt_supervised_tool_batch(&running)
            .await
            .expect("supervised checkpoint should revalidate")
            .expect("supervised checkpoint should be adoptable");
        assert_eq!(adopted.approval_id(), requested.approval_id());
        assert_eq!(adopted.tool_call_id(), requested.tool_call_id());
        assert_eq!(adopted.provider_turns(), 1);
        assert_eq!(adopted.total_tool_calls(), 1);
        assert_eq!(adopted.continuation_result_count(), 1);
        assert_eq!(fixture.mock.request_count(), 1);
        let consumed = checkpoint_service
            .consume_supervised_before_provider(&running, &adopted)
            .await
            .expect("supervised checkpoint should consume once");
        assert!(consumed.latest_checkpoint_id().is_none());
        assert!(matches!(
            checkpoint_service
                .consume_supervised_before_provider(&consumed, &adopted)
                .await,
            Err(AiError::Conflict)
        ));
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id.0)
            .await
            .expect("recovered run lookup should succeed")
            .expect("recovered run should exist");
        assert_eq!(run.state, AiRunState::Running.as_str());
    }

    #[tokio::test]
    async fn ambiguous_supervised_resolver_execution_is_never_replayed() {
        let fixture = fixture(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("ambiguous-supervised-response".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "ambiguous-supervised-call".to_owned(),
                tool_id: "records.update".to_owned(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "ambiguous-supervised-call".to_owned(),
                delta: "{\"recordId\":\"55\"}".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "ambiguous-supervised-call".to_owned(),
                arguments: json!({"recordId": "55"}),
            },
            ProviderEvent::Usage {
                input_tokens: 20,
                output_tokens: 8,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("ambiguous-supervised-response".to_owned()),
            },
        ])
        .await;
        let (service, requested) = stage_approved_supervised_call(&fixture).await;
        fixture.fail_execution.store(true, Ordering::SeqCst);
        let route = AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::Local,
            "continue_supervised_tool_result",
            "none",
            "egress-v1",
        )
        .expect("recovery route should validate");
        let outcome = service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                route,
            )
            .await
            .expect("ambiguous execution should close durably");
        assert!(matches!(
            outcome,
            AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id }
                if tool_call_id == requested.tool_call_id()
        ));
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
        let (session_events, inbox_events) = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    let session_events = tx
                        .query::<AiSessionEventRecord>()
                        .default_order()
                        .limit(32)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let inbox_events = tx
                        .query::<AiInboxEventRecord>()
                        .default_order()
                        .limit(32)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((session_events, inbox_events))
                })
            })
            .await
            .expect("tool and terminal lifecycle should query");
        let started = session_events
            .iter()
            .filter(|event| event.event_type == "application_tool_started")
            .collect::<Vec<_>>();
        let terminal = session_events
            .iter()
            .filter(|event| event.event_type == "run_recovery_required")
            .collect::<Vec<_>>();
        assert_eq!(started.len(), 1);
        assert_eq!(terminal.len(), 1);
        assert_eq!(terminal[0].run_id, Some(run.id));
        assert!(started[0].sequence < terminal[0].sequence);
        assert_eq!(
            inbox_events
                .iter()
                .filter(|event| event.event_type == "run_recovery_required")
                .count(),
            1
        );
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should remain auditable");
        assert_eq!(approval.state, "consumed");
        assert_eq!(approval.consumed_uses, 1);
        let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
            .await
            .expect("tool lookup should succeed")
            .expect("tool should remain auditable");
        assert_eq!(call.state, "executing");
        assert!(call.protected_result.is_none());
        assert!(matches!(
            service
                .execute_approved(
                    requested.lease(),
                    requested.approval_id(),
                    requested.tool_call_id(),
                    AiToolResultEgressRoute::new(
                        "mock-profile",
                        "local-mock",
                        AiDestinationTrust::Local,
                        "continue_supervised_tool_result",
                        "none",
                        "egress-v1",
                    )
                    .expect("replay route should validate"),
                )
                .await,
            Err(AiError::Conflict)
        ));
    }

    #[test]
    fn ordinary_provider_plan_still_rejects_custom_tools() {
        let request = ModelRequest {
            model: "mock-model".to_owned(),
            instructions: vec![],
            input: vec![],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::ProviderRetained,
            tools: vec![ModelToolDefinition {
                tool_id: "records.read".to_owned(),
                provider_name: "records_read".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                description: "Read records".to_owned(),
                parameters: json!({"type": "object"}),
                strict: true,
                defer_loading: false,
            }],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        };
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let scope = AiScope::new("test", "test");
        let budget = AiBudgetReservationRequest {
            scope: scope.clone(),
            session_id,
            run_id,
            attempt_id: Uuid::new_v4(),
            lease_generation: 1,
            provider_kind: ProviderKind::OpenAiCompatible,
            model: request.model.clone(),
            reasoning_effort: request.reasoning_effort,
            pricing_policy_version: "test".to_owned(),
            estimate: AiBudgetAmounts {
                runs: 1,
                ..Default::default()
            },
            idempotency_key: "test".to_owned(),
            expires_at: OffsetDateTime::now_utc() + Duration::minutes(1),
        };
        let manifest = AiEgressManifest {
            provider_profile_id: "test".to_owned(),
            provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
            model: request.model.clone(),
            destination: "local".to_owned(),
            destination_trust: AiDestinationTrust::Local,
            capability: AiEgressCapability::ModelInference,
            scope,
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: vec![],
            estimated_bytes: 0,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: "test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "test".to_owned(),
            consent_reference: None,
        };
        assert!(matches!(
            AiProviderCallPlan::new(
                ProviderKind::OpenAiCompatible,
                request,
                budget,
                vec![manifest],
                "test"
            ),
            Err(AiError::InvalidInput(_))
        ));
    }

    #[test]
    fn parked_wait_request_is_opaque_exact_and_provider_retained_only() {
        let principal = AuthPrincipal::from(
            AuthUser::new("parked-wait-owner".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    ..AccessTokenMetadata::default()
                }),
        );
        let lease = AiRunLease::test_running(principal.reference());
        let descriptor = AiProviderSessionDescriptor::new(
            ProviderKind::OpenAi,
            "parked-wait-profile",
            "coordinator-test-model",
            "a".repeat(64),
            "responses/v1",
            "b".repeat(64),
        )
        .expect("test provider-session descriptor should validate");
        let binding_id = Uuid::new_v4();
        let claim = AiProviderSessionClaim {
            binding_id,
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            run_lease_generation: lease.lease_generation(),
            binding_claim_generation: 4,
            binding_row_version: 7,
            claim_expires_at: lease.lease_expires_at(),
            through_message_sequence: 1,
            transcript_fingerprint: "c".repeat(64),
            principal_reference: lease.principal_reference().clone(),
            descriptor,
        };
        let result = AiProviderCallResult::test_result(
            &lease,
            None,
            "parked-provider-response",
            vec![("parked-call", "records.read", json!({"id": 7}))],
        )
        .test_with_provider_session_claim(claim);
        let checkpoint_id = Uuid::new_v4();
        let request = result
            .provider_session_wait_park_request(
                &lease,
                AiProviderSessionWaitIdentity::approval(AiApprovalId::new()),
                checkpoint_id,
                "d".repeat(64),
            )
            .expect("exact retained result should produce an opaque park request");
        assert_eq!(request.binding_id(), binding_id);
        assert_eq!(request.run_id(), lease.run_id());
        assert_eq!(request.attempt_id(), lease.attempt_id());
        assert_eq!(request.source_checkpoint_id(), checkpoint_id);
        assert_eq!(request.source_checkpoint_fingerprint(), "d".repeat(64));
        assert!(crate::valid_sha256(request.continuation_fingerprint()));
        assert!(!format!("{request:?}").contains("parked-provider-response"));
        assert!(!format!("{request:?}").contains("records.read"));

        let mut stateless = result.clone();
        stateless.request_snapshot.continuation_mode = ModelContinuationMode::StatelessReplay;
        assert!(matches!(
            stateless.provider_session_wait_park_request(
                &lease,
                AiProviderSessionWaitIdentity::approval(AiApprovalId::new()),
                checkpoint_id,
                "d".repeat(64),
            ),
            Err(AiError::Conflict)
        ));
        assert!(matches!(
            result.provider_session_wait_park_request(
                &lease,
                AiProviderSessionWaitIdentity::approval(AiApprovalId::new()),
                checkpoint_id,
                "not-a-fingerprint",
            ),
            Err(AiError::Conflict)
        ));
    }
}
