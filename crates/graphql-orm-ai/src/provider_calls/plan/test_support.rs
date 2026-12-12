//! Plan constructors for unit tests.

use super::types::AiPlanToolRuleBinding;
use crate::{
    AiApprovalRule, AiBudgetAmounts, AiBudgetReservationRequest, AiProviderCallPlan, AiRunLease,
    ModelContinuation, ModelRequest, ProviderKind, ToolMaturity,
};
#[cfg(all(test, feature = "sqlite"))]
use crate::{
    AiEgressCapability, AiEgressManifest, ModelBuiltinTool, ModelContinuationMode, ModelInputBlock,
};

impl AiProviderCallPlan {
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
