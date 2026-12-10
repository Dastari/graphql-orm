//! Application tool call classification under current access and approval policy.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApprovalRule, AiError, AiProviderCallResult, AiRunLease, AiToolCallId, AiToolOperationDomain,
    AiToolOperationKind, AiToolRisk, GraphqlInvocationContext, ToolMaturity,
};

use super::super::support::{
    build_tool_request, validate_provider_binding, validate_session_binding,
    validate_supervised_descriptor,
};
use super::super::types::{AiApplicationToolCallContext, AiApplicationToolDisposition};
use super::OrmAiApplicationToolCallService;

impl OrmAiApplicationToolCallService {
    /// Classifies one validated registered application call under current policy.
    ///
    /// # Errors
    ///
    /// Fails closed for stale provider/session bindings, invalid arguments,
    /// unsupported descriptors, or current access/policy denial. Generated
    /// capabilities are compiled through their existing closed typed paths.
    pub async fn classify_tool_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
    ) -> Result<AiApplicationToolDisposition, AiError> {
        validate_provider_binding(self, lease, provider_result, context)?;
        let call = &provider_result.tool_calls()[context.tool_call_index];
        if serde_json::to_vec(call.arguments())
            .map_err(|_| AiError::Forbidden)?
            .len()
            > self.limits.maximum_argument_bytes
        {
            return Err(AiError::Forbidden);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        self.current_access(lease, &context.scope).await?;
        let Some(descriptor) = self.runtime.tool_catalog().descriptor(call.tool_id()) else {
            let invocation = GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id: AiToolCallId::new(),
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: context.causation_id.clone(),
                delegation_reference: context.delegation_reference.clone(),
                idempotency_key: None,
            };
            if self
                .runtime
                .tool_catalog()
                .mutation_capability(call.tool_id())
                .is_some()
            {
                let prepared = self.runtime.prepare_mutation_capability(
                    call.tool_id(),
                    call.tool_fingerprint(),
                    call.arguments().clone(),
                    invocation,
                )?;
                let authorization = self
                    .runtime
                    .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                    .await?;
                return match (
                    prepared.execution_policy(),
                    authorization.approval_requirement(),
                ) {
                    (
                        graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic,
                        AiApprovalRule::None,
                    ) => Ok(AiApplicationToolDisposition::AutomaticMutation),
                    (
                        graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired,
                        AiApprovalRule::OneShot,
                    ) => Ok(AiApplicationToolDisposition::ApprovalRequired),
                    _ => Err(AiError::Forbidden),
                };
            }
            self.runtime
                .preauthorize_query_capability(
                    lease.principal_reference(),
                    call.tool_id(),
                    call.tool_fingerprint(),
                    call.arguments().clone(),
                    invocation,
                )
                .await?;
            return Ok(AiApplicationToolDisposition::ReadOnly);
        };
        if descriptor.fingerprint != call.tool_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let request = build_tool_request(
            lease,
            AiToolCallId::new(),
            descriptor,
            call.arguments().clone(),
            context,
            None,
        )?;
        let authorization = self
            .runtime
            .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
            .await?;
        if descriptor.operation_kind == AiToolOperationKind::Query
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::ReadOnly
            && descriptor.risk == AiToolRisk::ReadOnly
            && descriptor.idempotent
            && authorization.approval_requirement() == AiApprovalRule::None
        {
            return Ok(AiApplicationToolDisposition::ReadOnly);
        }
        if crate::runtime::is_automatic_application_mutation(descriptor) {
            return match authorization.approval_requirement() {
                AiApprovalRule::None => Ok(AiApplicationToolDisposition::AutomaticMutation),
                AiApprovalRule::OneShot => Ok(AiApplicationToolDisposition::ApprovalRequired),
                _ => Err(AiError::Forbidden),
            };
        }
        validate_supervised_descriptor(descriptor, call.tool_fingerprint())?;
        if authorization.approval_requirement() == AiApprovalRule::OneShot {
            Ok(AiApplicationToolDisposition::ApprovalRequired)
        } else {
            Err(AiError::Forbidden)
        }
    }
}
