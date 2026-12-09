//! Classified native tool and generated mutation plan constructors for
//! [`AiProviderCallPlan`].

use super::super::plan::{AiPlanToolRuleBinding, AiProviderCallPlan};
use crate::{
    AiApprovalRule, AiBudgetReservationRequest, AiEgressManifest, AiError, AiToolPolicySet,
    ModelInputBlock, ModelRequest, ProviderKind, ToolMaturity,
};

impl AiProviderCallPlan {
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
}
