//! Supervised tool plan constructors for [`AiProviderCallPlan`].

use super::super::plan::{AiPlanToolRuleBinding, AiProviderCallPlan};
use crate::{
    AiBudgetReservationRequest, AiEgressManifest, AiError, AiToolPolicySet, ModelRequest,
    ProviderKind,
};

impl AiProviderCallPlan {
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
}
