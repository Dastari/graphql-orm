//! Server-authored provider call plan, bindings, and accessors.

use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(doc)]
use super::executor::AiProviderCallExecutor;
use super::limits::{AiProviderEgressRequirement, MAXIMUM_PROVIDER_TRANSFERS};
#[cfg(all(test, feature = "sqlite"))]
use crate::ModelBuiltinTool;
use crate::{
    AiApprovalRule, AiBudgetReservationRequest, AiEgressCapability, AiEgressManifest, AiError,
    ModelContinuationMode, ModelInputBlock, ModelRequest, ProviderKind, ToolMaturity,
};
#[cfg(test)]
use crate::{AiBudgetAmounts, AiRunLease, ModelContinuation};

/// Server-authored, exact plan for one provider call.
///
/// Custom application tools are accepted only by [`Self::new_with_tools`],
/// which verifies every definition against an exact registered descriptor and
/// an explicit fingerprint-bound policy set. This plan is still only one
/// provider turn; durable tool execution and continuation use the dedicated
/// fenced tool-call service and bounded loop guard.
#[derive(Clone, Debug)]
pub struct AiProviderCallPlan {
    pub(super) provider_kind: ProviderKind,
    pub(super) request: ModelRequest,
    pub(super) budget: AiBudgetReservationRequest,
    pub(super) transfers: Vec<AiEgressManifest>,
    pub(super) correlation_id: String,
    pub(super) tool_rule_bindings: Vec<AiPlanToolRuleBinding>,
    pub(super) classified_native: bool,
    pub(super) capability_offering:
        Option<crate::capability_delivery::AiCapabilityOfferingPlanGuard>,
    pub(super) native_reset_evidence:
        Option<Arc<crate::provider_session::AiVerifiedNativeContinuation>>,
    /// Admitted on the per-turn share only; redeemable solely through a provider session whose
    /// registered adapter freezes its tool surface.
    pub(super) frozen_tool_surface_admission: bool,
    pub(super) task_context: Option<Arc<crate::AiPreparedTaskContinuationContext>>,
    pub(super) replan_continuation: Option<Arc<crate::AiAgentContinuation>>,
    pub(super) task_context_only: bool,
    pub(super) static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
}

#[derive(Clone, Debug)]
pub(super) struct AiPlanToolRuleBinding {
    pub(super) fingerprint: String,
    pub(super) maturity: ToolMaturity,
    pub(super) approval: AiApprovalRule,
}

/// Input-token admission of one prepared task-context continuation.
///
/// Returns `Ok(false)` when the reservation covers the whole sealed figure, and `Ok(true)` when
/// a provider-retained continuation's reservation covers only the per-turn share (the whole
/// figure minus the tool surface frozen at registration). The caller must then redeem the
/// admission only through a provider session that proves the frozen surface.
pub(super) fn task_context_budget_admission(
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

impl AiProviderCallPlan {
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

    pub(super) fn new_internal(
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

    pub(crate) fn is_continuation(&self) -> bool {
        self.request.continuation.is_some()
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
