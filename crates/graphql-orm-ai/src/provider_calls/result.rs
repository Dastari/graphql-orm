//! Normalized provider tool-call and turn-result contracts.

use std::collections::BTreeSet;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::usage::AiProviderBuiltinUsage;
use crate::{
    AiBudgetAmounts, AiBudgetReservationId, AiEgressManifest, AiError,
    AiPersistedApplicationToolCall, AiRunLease, ModelContinuation, ModelContinuationMode,
    ModelConversationMessage, ModelConversationToolCall, ModelInputBlock, ModelRequest,
    ProviderEvent, ProviderKind,
};
#[cfg(test)]
use crate::{AiEgressCapability, AiScope};

/// Exact custom application-tool request normalized from one provider turn.
///
/// Fields are private so callers cannot manufacture a provider-originated
/// request or swap its descriptor fingerprint before durable execution.
#[derive(Clone, Debug)]
pub struct AiProviderToolCall {
    pub(super) call_id: String,
    pub(super) tool_id: crate::AiToolId,
    pub(super) provider_name: String,
    pub(super) tool_fingerprint: String,
    pub(super) arguments: serde_json::Value,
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
    pub(super) session_id: crate::AiSessionId,
    pub(super) run_id: crate::AiRunId,
    pub(super) attempt_id: uuid::Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: ProviderKind,
    pub(super) provider_model: String,
    pub(super) events: Vec<ProviderEvent>,
    pub(super) usage: AiBudgetAmounts,
    pub(super) cached_input_tokens: u64,
    pub(super) builtin_usage: AiProviderBuiltinUsage,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: AiBudgetReservationId,
    pub(super) previous_response_id: Option<String>,
    pub(super) previous_continuation_reference: Option<String>,
    pub(super) tool_calls: Vec<AiProviderToolCall>,
    pub(super) request_snapshot: ModelRequest,
    pub(super) model_inference_manifest: AiEgressManifest,
    pub(super) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(super) interactive_tool_results: Vec<AiPersistedApplicationToolCall>,
    pub(super) native_control_receipts: Vec<crate::AiNativeToolControlReceipt>,
    pub(super) provider_session_claim: Option<crate::AiProviderSessionClaim>,
    pub(super) static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
    /// Whether the dispatching provider declared that it retains responses
    /// (`ProviderCapabilities::provider_retained_continuation`; for OpenAI the
    /// `store` flag it sent). Read from the registered provider at dispatch.
    pub(super) provider_retains_responses: bool,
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
pub(super) fn test_model_inference_manifest(lease: &AiRunLease, model: &str) -> AiEgressManifest {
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
