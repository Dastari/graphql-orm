//! Preparation of native blocked application tool call starts and protection policies.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_runs::PreparedToolCallStart;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{AiError, AiProviderCallResult, AiRunLease, AiToolCallId, GraphqlInvocationContext};

use super::super::support::{
    build_tool_request, canonical_json_hash, protection_context, provider_call_key, risk_value,
    validate_session_binding,
};
use super::super::types::{AiApplicationToolCallContext, AiApplicationToolDisposition};
use super::OrmAiApplicationToolCallService;

impl OrmAiApplicationToolCallService {
    pub(crate) async fn prepare_native_blocked_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
    ) -> Result<(PreparedToolCallStart, crate::AiContentProtectionPolicy), AiError> {
        if self
            .classify_tool_call(lease, provider_result, &context)
            .await?
            == AiApplicationToolDisposition::ReadOnly
        {
            return Err(AiError::Forbidden);
        }
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }
        let id = AiToolCallId::new();
        let (descriptor, request, is_static) = if let Some(descriptor) = self
            .runtime
            .tool_catalog()
            .descriptor(provider_call.tool_id())
            .cloned()
        {
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                provider_call.arguments().clone(),
                &context,
                None,
            )?;
            (descriptor, request, true)
        } else {
            let prepared = self.runtime.prepare_mutation_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
                GraphqlInvocationContext {
                    run_id: lease.run_id(),
                    tool_call_id: id,
                    scope: context.scope.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    idempotency_key: None,
                },
            )?;
            (
                prepared.descriptor().clone(),
                prepared.request().clone(),
                false,
            )
        };
        let execution_provenance = if is_static {
            Some(
                crate::AiToolExecutionProvenance::from_provider_call(
                    lease,
                    provider_result,
                    provider_call.call_id(),
                    &descriptor,
                    &request,
                    session
                        .execution_selection
                        .as_deref()
                        .map(crate::AiSessionExecutionSelection::decode)
                        .transpose()?,
                )
                .map_err(|_| AiError::Conflict)?,
            )
        } else {
            None
        };
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        Ok((
            PreparedToolCallStart {
                id: id.0,
                provider_call_key: provider_call_key(lease, provider_call.call_id()),
                provider_call_id: provider_call.call_id().to_owned(),
                provider_kind: provider_result.provider_kind().as_str().to_owned(),
                provider_model: provider_result.provider_model().to_owned(),
                provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                budget_reservation_id: provider_result.budget_reservation_id().0,
                provider_turn_index: i64::from(context.provider_turn_index),
                tool_call_index: i64::try_from(context.tool_call_index)
                    .map_err(|_| AiError::Conflict)?,
                tool_id: descriptor.id.as_str().to_owned(),
                tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                execution_provenance,
                native_preflight_refusal: None,
                protected_arguments,
                argument_hash: canonical_json_hash(provider_call.arguments())?,
                risk: risk_value(descriptor.risk).to_owned(),
                idempotency_key: None,
                correlation_id: context.correlation_id,
                causation_id: context.causation_id,
                delegation_reference: context.delegation_reference,
                started_event: None,
                expected_owner_principal_kind: session.owner_principal_kind,
                expected_owner_subject: session.owner_subject,
                expected_scope_kind: context.scope.kind,
                expected_scope_id: context.scope.id,
                expected_tenant_id: context.scope.tenant_id,
            },
            policy,
        ))
    }
}
