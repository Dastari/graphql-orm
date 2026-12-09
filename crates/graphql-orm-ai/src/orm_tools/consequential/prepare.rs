//! Consequential tool-call validation, preauthorization, canonical preview, and request preparation.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_runs::PreparedToolCallStart;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApprovalBinding, AiApprovalRule, AiCanonicalActionPreview, AiError, AiProviderCallResult,
    AiRunLease, AiToolCallId, GraphqlInvocationContext, ToolMaturity,
};

use super::super::support::{
    build_approval_binding, build_tool_request, canonical_json_hash, protection_context,
    provider_call_key, risk_value, validate_approval_descriptor, validate_provider_binding,
    validate_session_binding,
};
use super::super::types::AiApplicationToolCallContext;
use super::OrmAiConsequentialToolCallService;

pub(in crate::orm_tools) struct PreparedConsequentialRequest {
    pub(in crate::orm_tools) call: PreparedToolCallStart,
    pub(in crate::orm_tools) binding: AiApprovalBinding,
    pub(in crate::orm_tools) preview: AiCanonicalActionPreview,
    pub(in crate::orm_tools) policy: crate::AiContentProtectionPolicy,
    pub(in crate::orm_tools) context: AiApplicationToolCallContext,
    pub(in crate::orm_tools) tool_maturity: ToolMaturity,
}

impl OrmAiConsequentialToolCallService {
    pub(in crate::orm_tools) async fn prepare_consequential_request(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        id: AiToolCallId,
    ) -> Result<PreparedConsequentialRequest, AiError> {
        validate_provider_binding(&self.application_tools, lease, provider_result, &context)?;
        if provider_result.provider_session_claim().is_some()
            && self.provider_session_service.is_none()
        {
            return Err(AiError::RuntimeNotReady);
        }
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let argument_bytes = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.application_tools.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }
        let session = AiSessionRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &lease.session_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let current = crate::orm_support::heap_future(|| {
            self.application_tools.current_access(lease, &context.scope)
        })
        .await?;
        let policy = crate::orm_support::heap_future(|| {
            self.application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(current.principal(), &context.scope)
        })
        .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let idempotency_key = None;
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id: id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: None,
        };
        let (descriptor, request, preauthorization, binding_fingerprint) = if let Some(descriptor) =
            self.application_tools
                .runtime
                .tool_catalog()
                .descriptor(provider_call.tool_id())
                .cloned()
        {
            validate_approval_descriptor(&descriptor, provider_call.tool_fingerprint())?;
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                provider_call.arguments().clone(),
                &context,
                None,
            )?;
            let preauthorization = crate::orm_support::heap_future(|| {
                self.application_tools.runtime.preauthorize_tool(
                    lease.principal_reference(),
                    &descriptor.id,
                    &request,
                )
            })
            .await?;
            let fingerprint = descriptor.fingerprint.clone();
            (descriptor, request, preauthorization, fingerprint)
        } else {
            let prepared = self.application_tools.runtime.prepare_mutation_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
                invocation,
            )?;
            if prepared.execution_policy()
                != graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired
            {
                return Err(AiError::Forbidden);
            }
            let preauthorization = crate::orm_support::heap_future(|| {
                self.application_tools
                    .runtime
                    .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
            })
            .await?;
            let descriptor = prepared.descriptor().clone();
            let request = prepared.request().clone();
            (
                descriptor,
                request,
                preauthorization,
                provider_call.tool_fingerprint().to_owned(),
            )
        };
        if preauthorization.approval_requirement() != AiApprovalRule::OneShot {
            return Err(AiError::Forbidden);
        }
        let preview = crate::orm_support::heap_future(|| {
            self.preview_builder
                .build_preview(preauthorization.principal(), &descriptor, &request)
        })
        .await?;
        let binding = build_approval_binding(
            lease,
            id,
            &descriptor,
            &binding_fingerprint,
            &argument_hash,
            &context.scope,
            context.delegation_reference.clone(),
            &preauthorization,
            &preview,
        )?;
        let protected_arguments = crate::orm_support::heap_future(|| {
            self.application_tools.protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
        })
        .await?;
        let provenance = if self
            .application_tools
            .runtime
            .tool_catalog()
            .descriptor(provider_call.tool_id())
            .is_some()
        {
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
        let provenance = crate::orm_support::heap_future(|| {
            self.application_tools
                .bind_original_provider_cursor(lease, provenance)
        })
        .await?;
        self.application_tools
            .runtime
            .preflight_tool_result_media(&descriptor, provider_result.provider_kind())?;
        let call = PreparedToolCallStart {
            execution_provenance: provenance,
            native_preflight_refusal: None,
            id: id.0,
            provider_call_key,
            provider_call_id: provider_call.call_id().to_owned(),
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            provider_model: provider_result.provider_model().to_owned(),
            provider_response_id: provider_result.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider_result.budget_reservation_id().0,
            provider_turn_index: i64::from(context.provider_turn_index),
            tool_call_index: i64::try_from(context.tool_call_index)
                .map_err(|_| AiError::InvalidInput("tool call index is invalid".to_owned()))?,
            tool_id: descriptor.id.as_str().to_owned(),
            tool_fingerprint: binding_fingerprint,
            protected_arguments,
            argument_hash,
            risk: risk_value(descriptor.risk).to_owned(),
            idempotency_key,
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            started_event: None,
            expected_owner_principal_kind: session.owner_principal_kind,
            expected_owner_subject: session.owner_subject,
            expected_scope_kind: context.scope.kind.clone(),
            expected_scope_id: context.scope.id.clone(),
            expected_tenant_id: context.scope.tenant_id.clone(),
        };
        Ok(PreparedConsequentialRequest {
            call,
            binding,
            preview,
            policy,
            context,
            tool_maturity: descriptor.maturity,
        })
    }
}
