//! Turn-shape, tool-classification, and continuation predicates for [`AiProviderCallPlan`].

use super::AiProviderCallPlan;
use crate::{AiApprovalRule, ModelContinuationMode, ModelInputBlock, ToolMaturity};

impl AiProviderCallPlan {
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
}
