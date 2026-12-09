use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_support::map_orm;
use crate::persisted_state::ToolCallState;
use crate::persistence::{AiBudgetReservationRecord, AiSessionRecord, AiToolCallRecord};
use crate::{
    AiApprovalBinding, AiApprovalId, AiApprovalRule, AiCanonicalActionPreview, AiError, AiRunLease,
    AiScope, AiToolCallId, AiToolDescriptor, AiToolId, GraphqlInvocationContext,
    ToolGraphqlRequest,
};

use super::super::consequential::OrmAiConsequentialToolCallService;
use super::super::support::{
    build_approval_binding, build_tool_request, canonical_json_hash, protection_context,
    validate_approval_descriptor, validate_session_binding,
};
use super::super::types::{AiApplicationToolCallContext, AiToolResultEgressRoute};

// Private phase data, not execution authority: consumption and fresh resolver
// authorization still occur in the execution phase under the current fence.
pub(super) struct PreparedApprovedExecution {
    pub(super) route: AiToolResultEgressRoute,
    pub(super) call: Box<AiToolCallRecord>,
    pub(super) scope: AiScope,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) correlation_id: String,
    pub(super) context: AiApplicationToolCallContext,
    pub(super) policy: crate::AiContentProtectionPolicy,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) request: ToolGraphqlRequest,
    pub(super) binding: AiApprovalBinding,
    pub(super) preview: AiCanonicalActionPreview,
    pub(super) provenance: Option<crate::AiToolExecutionProvenance>,
    pub(super) prepared: Option<crate::AiPreparedGraphqlMutation>,
    pub(super) disclosure_schema_fingerprint: String,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
}

impl OrmAiConsequentialToolCallService {
    // Construct each phase inside a factory returning a boxed future. Its
    // construction temporaries disappear before the phase is polled, rather
    // than inflating every caller's async polling frame.
    pub(super) fn prepare_approved_execution<'a>(
        &'a self,
        lease: &'a AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        route: AiToolResultEgressRoute,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PreparedApprovedExecution, AiError>> + 'a>,
    > {
        Box::pin(async move {
            route.validate()?;
            let call = AiToolCallRecord::find_by_id(
                self.application_tools.run_service.custody_database(),
                &tool_call_id.0,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
            if call.run_id != lease.run_id().0
                || call.lease_generation != lease.lease_generation()
                || call.state != ToolCallState::WaitingApproval.as_str()
                || call.approval_id != Some(approval_id.0)
                || call.completed_at.is_some()
                || call.protected_result.is_some()
            {
                return Err(AiError::Conflict);
            }
            let session = AiSessionRecord::find_by_id(
                self.application_tools.run_service.custody_database(),
                &lease.session_id().0,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
            let scope = AiScope {
                kind: session.scope_kind.clone(),
                id: session.scope_id.clone(),
                tenant_id: session.tenant_id.clone(),
            };
            validate_session_binding(&session, lease, &scope)?;
            let tool_id = AiToolId::parse(call.tool_id.clone())?;
            let provider_kind = call
                .provider_kind
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let provider_model = call
                .provider_model
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let budget_reservation_id = call
                .budget_reservation_id
                .ok_or(AiError::PersistenceFailed)?;
            let correlation_id = call
                .correlation_id
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let causation_id = call
                .causation_id
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let reservation = AiBudgetReservationRecord::find_by_id(
                self.application_tools.run_service.custody_database(),
                &budget_reservation_id,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::PersistenceFailed)?;
            if reservation.attempt_id != lease.attempt_id()
                || reservation.lease_generation != lease.lease_generation()
            {
                self.application_tools
                    .run_service
                    .validate_native_approved_budget(
                        lease,
                        approval_id,
                        tool_call_id,
                        budget_reservation_id,
                    )
                    .await?;
            }
            if reservation.session_id != lease.session_id().0
                || reservation.run_id != lease.run_id().0
                || reservation.provider_kind != provider_kind
                || reservation.provider_model != provider_model
                || reservation.state != "committed"
                || reservation.actual_runs != Some(1)
                || reservation.reconciled_at.is_none()
            {
                return Err(AiError::PersistenceFailed);
            }
            let current = self.application_tools.current_access(lease, &scope).await?;
            let policy = self
                .application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(current.principal(), &scope)
                .await?;
            if !policy.ready || policy.scope != scope {
                return Err(AiError::RuntimeNotReady);
            }
            let arguments = self
                .application_tools
                .open(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_tool_calls",
                        tool_call_id.0,
                        "protected_arguments",
                        &scope,
                    ),
                    call.protected_arguments
                        .as_ref()
                        .ok_or(AiError::PersistenceFailed)?,
                )
                .await?;
            if canonical_json_hash(&arguments)? != call.argument_hash {
                return Err(AiError::PersistenceFailed);
            }
            let context = AiApplicationToolCallContext {
                provider_turn_index: u32::try_from(call.provider_turn_index)
                    .map_err(|_| AiError::PersistenceFailed)?,
                tool_call_index: usize::try_from(call.tool_call_index)
                    .map_err(|_| AiError::PersistenceFailed)?,
                scope: scope.clone(),
                correlation_id: correlation_id.clone(),
                causation_id: causation_id.clone(),
                delegation_reference: call.delegation_reference.clone(),
            };
            let invocation = GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: scope.clone(),
                correlation_id: correlation_id.clone(),
                causation_id: causation_id.clone(),
                delegation_reference: call.delegation_reference.clone(),
                idempotency_key: call.idempotency_key.clone(),
            };
            let (descriptor, request, preauthorization, binding_fingerprint, prepared) =
                if let Some(descriptor) = self
                    .application_tools
                    .runtime
                    .tool_catalog()
                    .descriptor(&tool_id)
                    .cloned()
                {
                    validate_approval_descriptor(&descriptor, &call.tool_fingerprint)?;
                    let request = build_tool_request(
                        lease,
                        tool_call_id,
                        &descriptor,
                        arguments,
                        &context,
                        call.idempotency_key.clone(),
                    )?;
                    let preauthorization = self
                        .application_tools
                        .runtime
                        .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                        .await?;
                    let fingerprint = descriptor.fingerprint.clone();
                    (descriptor, request, preauthorization, fingerprint, None)
                } else {
                    let prepared = self.application_tools.runtime.prepare_mutation_capability(
                        &tool_id,
                        &call.tool_fingerprint,
                        arguments,
                        invocation,
                    )?;
                    if prepared.execution_policy()
                        != graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired
                    {
                        return Err(AiError::Forbidden);
                    }
                    let preauthorization = self
                        .application_tools
                        .runtime
                        .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                        .await?;
                    let descriptor = prepared.descriptor().clone();
                    let request = prepared.request().clone();
                    (
                        descriptor,
                        request,
                        preauthorization,
                        call.tool_fingerprint.clone(),
                        Some(prepared),
                    )
                };
            let disclosure_schema_fingerprint = descriptor
                .graphql_contract
                .as_ref()
                .ok_or(AiError::Forbidden)?
                .disclosure_schema_fingerprint
                .clone();
            if preauthorization.approval_requirement() != AiApprovalRule::OneShot {
                return Err(AiError::Forbidden);
            }
            let preview = self
                .preview_builder
                .build_preview(preauthorization.principal(), &descriptor, &request)
                .await?;
            let binding = build_approval_binding(
                lease,
                tool_call_id,
                &descriptor,
                &binding_fingerprint,
                &call.argument_hash,
                &scope,
                call.delegation_reference.clone(),
                &preauthorization,
                &preview,
            )?;
            let provenance: Option<crate::AiToolExecutionProvenance> = call
                .execution_provenance
                .as_ref()
                .map(|value| {
                    serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)
                })
                .transpose()?;
            if provenance.as_ref().is_some_and(|origin| {
                origin.session_id() != lease.session_id()
                    || origin.run_id() != lease.run_id()
                    || origin.tool_call_id() != tool_call_id
                    || origin.provider_call_id() != call.provider_call_id
                    || origin.provider_kind().as_str() != provider_kind
                    || origin.provider_model() != provider_model
                    || origin.budget_reservation_id().0 != budget_reservation_id
                    || origin.tool_fingerprint() != descriptor.fingerprint
                    || origin.argument_hash() != call.argument_hash
                    || origin.approval_id().is_some()
            }) {
                return Err(AiError::Conflict);
            }
            if let Some(origin) = &provenance {
                self.application_tools
                    .runtime
                    .preflight_tool_result_media(&descriptor, origin.provider_kind())?;
            }
            if descriptor.result_media.is_some() && provenance.is_none() {
                return Err(AiError::Forbidden);
            }
            Ok(PreparedApprovedExecution {
                route,
                call: Box::new(call),
                scope,
                provider_kind,
                provider_model,
                correlation_id,
                context,
                policy,
                descriptor,
                request,
                binding,
                preview,
                provenance,
                prepared,
                disclosure_schema_fingerprint,
                expected_owner_principal_kind: session.owner_principal_kind,
                expected_owner_subject: session.owner_subject,
            })
        })
    }
}
