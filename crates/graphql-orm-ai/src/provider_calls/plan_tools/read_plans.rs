//! Read-only static tool, generated-query, and mixed read-capability plan
//! constructors for [`AiProviderCallPlan`].

use super::super::plan::{AiPlanToolRuleBinding, AiProviderCallPlan};
use crate::{
    AiApprovalRule, AiBudgetReservationRequest, AiEgressManifest, AiError, AiToolPolicySet,
    ModelRequest, ProviderKind, ToolMaturity,
};

impl AiProviderCallPlan {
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
}
