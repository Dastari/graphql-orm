//! Tool, capability-surface, and rule-usage plan constructors for [`AiProviderCallPlan`].

use std::collections::BTreeSet;
use std::sync::Arc;

use super::plan::{AiPlanToolRuleBinding, AiProviderCallPlan, task_context_budget_admission};
use crate::{
    AiAgentRuleResolution, AiApprovalRule, AiBudgetReservationRequest, AiEgressCapability,
    AiEgressManifest, AiError, AiRuleProviderCapability, AiRuleRunUsage, AiToolPolicySet,
    ModelBuiltinTool, ModelContinuation, ModelContinuationMode, ModelInputBlock, ModelRequest,
    ProviderKind, ToolMaturity,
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
