//! Result constructors for unit tests.

#[cfg(all(test, feature = "sqlite"))]
use crate::AiPersistedApplicationToolCall;
use crate::{
    AiBudgetAmounts, AiBudgetReservationId, AiEgressCapability, AiEgressManifest,
    AiProviderBuiltinUsage, AiProviderCallResult, AiProviderToolCall, AiRunLease, AiScope,
    ModelContinuation, ModelContinuationMode, ModelInputBlock, ModelRequest, ProviderEvent,
    ProviderKind,
};

impl AiProviderCallResult {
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
