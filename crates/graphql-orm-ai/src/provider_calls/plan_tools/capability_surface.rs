//! Crate-owned capability-surface plan constructors for [`AiProviderCallPlan`].

use std::sync::Arc;

use super::super::plan::{
    AiPlanToolRuleBinding, AiProviderCallPlan, task_context_budget_admission,
};
use crate::{
    AiApprovalRule, AiBudgetReservationRequest, AiEgressCapability, AiEgressManifest, AiError,
    AiToolPolicySet, ModelInputBlock, ModelRequest, ProviderKind, ToolMaturity,
};

impl AiProviderCallPlan {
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
}
