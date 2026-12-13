//! Unapproved-call request preparation, recovery marking and outer-binding validation.
use super::*;

impl OrmAiApplicationToolCallService {
    /// Builds the exact request of one unapproved read or automatic
    /// mutation, after the same registration and authorization checks as the
    /// direct definition.
    #[allow(clippy::type_complexity)]
    pub(super) async fn prepare_unapproved_request(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        id: AiToolCallId,
        resolved: &ResolvedApplicationCall,
        mode: UnapprovedToolMode,
        invocation: GraphqlInvocationContext,
    ) -> Result<
        (
            AiToolDescriptor,
            String,
            ToolGraphqlRequest,
            bool,
            Option<crate::AiPreparedGraphqlMutation>,
        ),
        AiError,
    > {
        Ok(match mode {
            UnapprovedToolMode::ReadOnly => {
                if let Some(descriptor) = self
                    .runtime
                    .tool_catalog()
                    .descriptor(&resolved.tool_id)
                    .cloned()
                {
                    let disclosure_fingerprint = self
                        .runtime
                        .tool_catalog()
                        .disclosure_schema(&resolved.tool_id)
                        .map(|schema| schema.fingerprint().to_owned())
                        .ok_or(AiError::Forbidden)?;
                    if descriptor.fingerprint != resolved.tool_fingerprint
                        || descriptor.operation_kind != AiToolOperationKind::Query
                        || descriptor.operation_domain != AiToolOperationDomain::Application
                        || descriptor.maturity != ToolMaturity::ReadOnly
                        || descriptor.risk != AiToolRisk::ReadOnly
                        || descriptor.approval != AiApprovalRule::None
                        || !descriptor.idempotent
                    {
                        return Err(AiError::Forbidden);
                    }
                    let contract = descriptor
                        .graphql_contract
                        .clone()
                        .ok_or(AiError::Forbidden)?;
                    let request = ToolGraphqlRequest {
                        document: descriptor.document.clone(),
                        operation_name: contract.operation_name.clone(),
                        contract,
                        variables: resolved.arguments.clone(),
                        invocation,
                    };
                    self.runtime
                        .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                        .await?;
                    (descriptor, disclosure_fingerprint, request, false, None)
                } else {
                    let compiled = self.runtime.tool_catalog().compile_query_capability(
                        &resolved.tool_id,
                        &resolved.tool_fingerprint,
                        resolved.arguments.clone(),
                    )?;
                    let (descriptor, disclosure, variables) = compiled.into_parts();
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
                    (
                        descriptor,
                        disclosure.fingerprint().to_owned(),
                        request,
                        true,
                        None,
                    )
                }
            }
            UnapprovedToolMode::AutomaticMutation => {
                if let Some(descriptor) = self
                    .runtime
                    .tool_catalog()
                    .descriptor(&resolved.tool_id)
                    .cloned()
                {
                    if descriptor.fingerprint != resolved.tool_fingerprint
                        || !crate::runtime::is_automatic_application_mutation(&descriptor)
                    {
                        return Err(AiError::Forbidden);
                    }
                    let request = build_tool_request(
                        lease,
                        id,
                        &descriptor,
                        resolved.arguments.clone(),
                        context,
                        None,
                    )?;
                    let authorization = self
                        .runtime
                        .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                        .await?;
                    if authorization.approval_requirement() != AiApprovalRule::None {
                        return Err(AiError::Forbidden);
                    }
                    let disclosure = self
                        .runtime
                        .tool_catalog()
                        .disclosure_schema(&descriptor.id)
                        .ok_or(AiError::Forbidden)?
                        .fingerprint()
                        .to_owned();
                    (descriptor, disclosure, request, false, None)
                } else {
                    let prepared = self.runtime.prepare_mutation_capability(
                        &resolved.tool_id,
                        &resolved.tool_fingerprint,
                        resolved.arguments.clone(),
                        invocation,
                    )?;
                    if prepared.execution_policy()
                        != graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic
                    {
                        return Err(AiError::Forbidden);
                    }
                    self.runtime
                        .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                        .await?;
                    let descriptor = prepared.descriptor().clone();
                    let disclosure_fingerprint = descriptor
                        .graphql_contract
                        .as_ref()
                        .ok_or(AiError::Forbidden)?
                        .disclosure_schema_fingerprint
                        .clone();
                    let request = prepared.request().clone();
                    (
                        descriptor,
                        disclosure_fingerprint,
                        request,
                        false,
                        Some(prepared),
                    )
                }
            }
        })
    }

    pub(super) async fn mark_automatic_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "automatic_mutation_uncertain",
                    Some("automatic_mutation_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }

    pub(super) fn validate_outer_binding(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
        route: &AiToolResultEgressRoute,
    ) -> Result<(), AiError> {
        route.validate()?;
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), lease)
            || result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || (result.provider_response_id().is_none() && !result.uses_stateless_continuation())
            || context.provider_turn_index >= self.limits.maximum_provider_turns
            || context.tool_call_index >= self.limits.maximum_calls_per_turn
            || context.tool_call_index >= result.tool_calls().len()
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }
}
