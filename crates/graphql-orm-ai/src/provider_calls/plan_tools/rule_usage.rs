//! Hierarchical rule-usage projection for [`AiProviderCallPlan`].

use std::collections::BTreeSet;

use super::super::plan::AiProviderCallPlan;
use crate::{
    AiAgentRuleResolution, AiApprovalRule, AiEgressManifest, AiError, AiRuleProviderCapability,
    AiRuleRunUsage, ModelBuiltinTool, ModelContinuation, ModelContinuationMode, ModelInputBlock,
    ToolMaturity,
};

impl AiProviderCallPlan {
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
}
