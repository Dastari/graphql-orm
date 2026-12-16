//! Generated GraphQL mutation capability preparation, execution, and dependent-effect guards.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;

use crate::{
    AiApprovalBinding, AiError, AiRegisteredToolExecutionBinding, AiToolId, ConsumedAiApproval,
    GraphqlInvocationContext, ToolGraphqlRequest,
};

use super::tool_execution::{approved_request_binding_matches, effective_approval_requirement};
use super::types::{
    AiPreparedGraphqlMutation, AiRuntime, AiToolExecutionResult, AiToolPreauthorization,
};

impl AiRuntime {
    /// Applies the installed dependent-effect policy to one registered
    /// generated mutation. Without an installed policy every mutation passes,
    /// as before the policy existed.
    fn permit_dependent_effects(
        &self,
        capability_id: &AiToolId,
        execution_policy: AiMutationExecutionPolicy,
    ) -> Result<(), AiError> {
        crate::dependent_effects::permit_generated_mutation(
            self.dependent_effect_policy.as_ref(),
            &self.tool_catalog,
            &self.generated_graphql_target_policy,
            capability_id,
            execution_policy,
        )
    }

    /// Compiles and target-policy admits one registered classified mutation.
    ///
    /// The returned value is not authority and cannot execute by itself. It
    /// binds the exact provider capability, closed plan, target, active
    /// finished SDL, semantic catalogue, document, variables, and disclosure
    /// contract for subsequent durable automatic or supervised handling.
    ///
    /// # Errors
    ///
    /// Fails closed for readiness, capability/plan drift, a disabled exact
    /// target binding, prohibited classification, or maturity mismatch.
    pub fn prepare_mutation_capability(
        &self,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        invocation: GraphqlInvocationContext,
    ) -> Result<AiPreparedGraphqlMutation, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let argument_hash = crate::canonical_json_hash(&plan);
        let compiled = self.tool_catalog.compile_mutation_capability(
            capability_id,
            capability_fingerprint,
            plan,
        )?;
        let execution_policy = compiled.execution_policy();
        let plan_fingerprint = compiled.plan_fingerprint().to_owned();
        let compiled_capability_fingerprint = compiled.capability_fingerprint().to_owned();
        let (compiled_policy, descriptor, disclosure_schema, variables) = compiled.into_parts();
        if execution_policy != compiled_policy
            || compiled_capability_fingerprint != capability_fingerprint
            || descriptor.maturity > self.maximum_tool_maturity
            || !self
                .generated_graphql_target_policy
                .allows_mutation(&descriptor, execution_policy)
        {
            return Err(AiError::Forbidden);
        }
        // Refuse a delete with a prohibited or unproven dependent effect
        // before any approval is requested for it.
        self.permit_dependent_effects(capability_id, execution_policy)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        Ok(AiPreparedGraphqlMutation {
            execution_policy,
            capability_fingerprint: compiled_capability_fingerprint,
            plan_fingerprint,
            argument_hash,
            descriptor,
            disclosure_schema,
            request,
        })
    }

    /// Rehydrates and evaluates current host policy for one exact prepared
    /// mutation without executing it.
    ///
    /// # Errors
    ///
    /// Fails closed for target-policy drift, current-principal outage
    /// ([`AiError::ToolAuthorityUnavailable`]) or refusal
    /// ([`AiError::ReauthorizationFailed`]), or host tool-policy denial.
    pub async fn preauthorize_prepared_mutation(
        &self,
        principal_reference: &PrincipalReference,
        prepared: &AiPreparedGraphqlMutation,
    ) -> Result<AiToolPreauthorization, AiError> {
        self.validate_prepared_mutation(prepared)?;
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, &prepared.descriptor, &prepared.request)
            .await
            .map_err(Self::map_tool_execution_error)?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(
                &prepared.descriptor,
                &authorization,
            ),
            tool_fingerprint: prepared.descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    /// Executes one exact classified automatic mutation under fresh authority.
    ///
    /// Durable callers must persist a pre-effect checkpoint before invoking
    /// this method. Any timeout, execution error, or post-call persistence
    /// ambiguity must converge the owning run to `RecoveryRequired` and must
    /// never automatically replay the mutation.
    ///
    /// # Errors
    ///
    /// Fails closed for a non-automatic classification, target drift, current
    /// policy/resolver denial, or bounded disclosure failure.
    pub async fn execute_prepared_automatic_mutation(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_prepared_automatic_mutation_admitted(principal_reference, prepared, None)
            .await
    }

    /// [`Self::execute_prepared_automatic_mutation`] with a final admission
    /// checked after principal rehydration, host tool policy and request
    /// context construction, immediately before the executor.
    pub(crate) async fn execute_prepared_automatic_mutation_admitted(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
        final_admission: Option<&dyn crate::execution::AiFinalAdmission>,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.validate_prepared_mutation(&prepared)?;
        if prepared.execution_policy != AiMutationExecutionPolicy::Automatic {
            return Err(AiError::Forbidden);
        }
        let effect_guard = self.mutation_effect_guard(&prepared)?;
        let (response, authorization) = self
            .tool_bridge
            .execute_generated_mutation(
                principal_reference,
                &prepared.descriptor.id,
                &prepared.capability_fingerprint,
                &prepared.descriptor,
                prepared.request,
                effect_guard,
                final_admission,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(
            &prepared.descriptor,
            &prepared.disclosure_schema,
            response,
            authorization,
        )
    }

    /// Executes one exact prepared mutation after one-shot approval consumption.
    ///
    /// # Errors
    ///
    /// Fails closed for a changed compiled plan/target, stale approval binding,
    /// non-supervised classification, changed fresh authority, resolver
    /// ambiguity, or disclosure failure.
    pub async fn execute_approved_prepared_mutation(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_approved_prepared_mutation_admitted(
            principal_reference,
            prepared,
            approval,
            binding,
            None,
        )
        .await
    }

    /// [`Self::execute_approved_prepared_mutation`] with a final admission
    /// checked after principal rehydration, bound host tool policy and
    /// request context construction, immediately before the executor.
    pub(crate) async fn execute_approved_prepared_mutation_admitted(
        &self,
        principal_reference: &PrincipalReference,
        prepared: AiPreparedGraphqlMutation,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
        final_admission: Option<&dyn crate::execution::AiFinalAdmission>,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.validate_prepared_mutation(&prepared)?;
        if !approved_prepared_mutation_matches(principal_reference, &prepared, approval, binding) {
            return Err(AiError::Forbidden);
        }
        let effect_guard = self.mutation_effect_guard(&prepared)?;
        approval.claim_execution()?;
        let registered = AiRegisteredToolExecutionBinding::generated_mutation(
            &prepared.descriptor.id,
            &prepared.capability_fingerprint,
            &prepared.descriptor,
            &prepared.request,
        )
        .map_err(|_| AiError::Forbidden)?;
        let (response, authorization) = self
            .tool_bridge
            .execute_registered_bound(
                principal_reference,
                &prepared.descriptor,
                prepared.request,
                registered,
                &binding.policy_version,
                &binding.authorization_state_digest,
                effect_guard,
                final_admission,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(
            &prepared.descriptor,
            &prepared.disclosure_schema,
            response,
            authorization,
        )
    }

    /// Builds the ORM effect guard for one prepared generated delete.
    ///
    /// Returns `None` when no dependent-effect policy is installed or the
    /// mutation is not a generated delete. With a policy installed, a delete
    /// whose capability, root entity or declaration cannot be found fails
    /// closed rather than executing unguarded.
    pub(super) fn mutation_effect_guard(
        &self,
        prepared: &AiPreparedGraphqlMutation,
    ) -> Result<Option<graphql_orm::graphql::orm::DependentDeleteGuard>, AiError> {
        use graphql_orm::graphql::orm::{DependentDeleteEffect, DependentDeleteGuard};
        use graphql_orm_operation_catalog::GeneratedGraphqlOperationCategory as Category;

        let Some(policy) = self.dependent_effect_policy.as_ref() else {
            return Ok(None);
        };
        let capability = self
            .tool_catalog
            .mutation_capability(&prepared.descriptor.id)
            .ok_or(AiError::Forbidden)?;
        let is_delete = matches!(
            capability.generated_category(),
            Some(Category::Delete | Category::DeleteMany)
        );
        if !is_delete {
            return Ok(None);
        }
        let root = capability
            .generated_entity_name()
            .ok_or(AiError::Forbidden)?;
        let declared = policy
            .declared_effects(capability.target_id(), root)
            .ok_or(AiError::Forbidden)?;
        let effects = declared
            .iter()
            .map(|effect| {
                let entity = effect.entity().to_owned();
                let kind = match effect.effect() {
                    crate::AiDependentEffectKind::Delete => DependentDeleteEffect::Delete(entity),
                    crate::AiDependentEffectKind::SetNull { field } => {
                        DependentDeleteEffect::SetNull(entity, field.clone())
                    }
                };
                (kind, effect.maximum_rows())
            })
            .collect();
        Ok(Some(DependentDeleteGuard::new(root.to_owned(), effects)))
    }

    fn validate_prepared_mutation(
        &self,
        prepared: &AiPreparedGraphqlMutation,
    ) -> Result<(), AiError> {
        if !self.start_gate.is_ready()
            || prepared.descriptor.maturity > self.maximum_tool_maturity
            || !self
                .generated_graphql_target_policy
                .allows_mutation(&prepared.descriptor, prepared.execution_policy)
        {
            return Err(AiError::Forbidden);
        }
        // Checked again immediately before execution, so an approval granted
        // earlier cannot carry a delete past the current policy.
        self.permit_dependent_effects(&prepared.descriptor.id, prepared.execution_policy)
    }
}

pub(super) fn approved_prepared_mutation_matches(
    principal_reference: &PrincipalReference,
    prepared: &AiPreparedGraphqlMutation,
    approval: &ConsumedAiApproval,
    binding: &AiApprovalBinding,
) -> bool {
    approved_request_binding_matches(principal_reference, &prepared.request, binding)
        && prepared.argument_hash() == binding.argument_hash
        && prepared.execution_policy == AiMutationExecutionPolicy::ApprovalRequired
        && approval.binding_hash() == binding.stable_hash()
        && !approval.approval_id().0.is_nil()
        && prepared.capability_fingerprint == binding.tool_fingerprint
        && prepared.descriptor.graphql_contract.as_ref() == Some(&binding.operation)
}
