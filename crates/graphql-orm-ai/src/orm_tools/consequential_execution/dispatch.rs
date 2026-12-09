use crate::persistence::AiToolCallRecord;
use crate::{
    AiApprovalId, AiError, AiRunLease, AiScope, AiSourceTrust, AiToolCallId, AiToolDescriptor,
    DataClassification,
};

use super::super::consequential::OrmAiConsequentialToolCallService;
use super::super::types::{
    AiApplicationToolCallContext, AiConsequentialToolCallOutcome, AiToolResultEgressRoute,
    ApprovedExecutionOutcome,
};
use super::prepare::PreparedApprovedExecution;

pub(super) struct DispatchedApprovedExecution {
    pub(super) route: AiToolResultEgressRoute,
    pub(super) call: Box<AiToolCallRecord>,
    pub(super) scope: AiScope,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) correlation_id: String,
    pub(super) context: AiApplicationToolCallContext,
    pub(super) policy: crate::AiContentProtectionPolicy,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema_fingerprint: String,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
    pub(super) running_lease: AiRunLease,
    pub(super) retained_origin: Option<crate::AiToolExecutionProvenance>,
    pub(super) outcome: ApprovedExecutionOutcome,
}

pub(super) enum DispatchedApprovedStep {
    Executed(Box<DispatchedApprovedExecution>),
    Recovery(AiConsequentialToolCallOutcome),
}

impl OrmAiConsequentialToolCallService {
    pub(super) fn consume_and_dispatch_approved<'a>(
        &'a self,
        lease: &'a AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        execution: PreparedApprovedExecution,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<DispatchedApprovedStep, AiError>> + 'a>,
    > {
        Box::pin(async move {
            let PreparedApprovedExecution {
                route,
                call,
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
                expected_owner_principal_kind,
                expected_owner_subject,
            } = execution;
            let consumed = crate::orm_support::heap_future(|| {
                self.approval_service
                    .consume_approval(lease, approval_id, &binding, &preview)
            })
            .await?;
            let (approval, running_lease) = consumed.into_parts();
            // Cancellation can win between consumption and dispatch. Re-check it
            // so a cancelled run never starts the resolver it was approved for.
            if !matches!(
                crate::orm_support::heap_future(|| self
                    .application_tools
                    .run_service
                    .cancellation(&running_lease))
                .await,
                Ok(None)
            ) {
                return Ok(DispatchedApprovedStep::Recovery(
                    crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            call.provider_response_id,
                        )
                    })
                    .await?,
                ));
            }
            let provenance = provenance
                .map(|origin| origin.with_effect_execution(&running_lease))
                .transpose()?;
            let retained_origin = provenance
                .clone()
                .map(|origin| {
                    origin
                        .with_consumed_approval(&approval, &binding)
                        .map_err(|_| AiError::Conflict)
                })
                .transpose()?;
            let approved_execution = async {
                if let Some(prepared) = prepared {
                    tokio::time::timeout(
                        self.application_tools
                            .limits
                            .maximum_execution_time
                            .unsigned_abs(),
                        self.application_tools
                            .runtime
                            .execute_approved_prepared_mutation(
                                running_lease.principal_reference(),
                                prepared,
                                &approval,
                                &binding,
                            ),
                    )
                    .await
                } else {
                    tokio::time::timeout(
                        self.application_tools
                            .limits
                            .maximum_execution_time
                            .unsigned_abs(),
                        self.application_tools
                            .runtime
                            .execute_approved_tool_with_provenance(
                                running_lease.principal_reference(),
                                &descriptor.id,
                                request,
                                &approval,
                                &binding,
                                provenance.clone(),
                            ),
                    )
                    .await
                }
            };
            let (execution, running_lease) = Box::pin(
                self.application_tools
                    .run_service
                    .run_with_lease_heartbeat(&running_lease, Box::pin(approved_execution)),
            )
            .await;
            let outcome = match execution {
                Ok(Ok(result)) => ApprovedExecutionOutcome {
                    model_output: result.model_output(),
                    classification: result.disclosure().maximum_classification,
                    source_trust: AiSourceTrust::ResolverResult,
                    failure_code: None,
                    policy_version: Some(result.policy_version().to_owned()),
                    authorization_digest: Some(result.authorization_state_digest().to_owned()),
                    audit_ref: result.response().application_audit_ref.clone(),
                },
                Ok(Err(AiError::ToolRejectedBeforeExecution(proof))) => {
                    let code = crate::AiApplicationToolFailureCode::NotStarted(proof.reason());
                    ApprovedExecutionOutcome {
                        model_output: crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                        classification: DataClassification::Public,
                        source_trust: AiSourceTrust::TrustedRuntime,
                        failure_code: Some(code),
                        policy_version: Some(binding.policy_version.clone()),
                        authorization_digest: Some(binding.authorization_state_digest.clone()),
                        audit_ref: None,
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    return Ok(DispatchedApprovedStep::Recovery(
                        crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                call.provider_response_id,
                            )
                        })
                        .await?,
                    ));
                }
            };
            Ok(DispatchedApprovedStep::Executed(Box::new(
                DispatchedApprovedExecution {
                    route,
                    call,
                    scope,
                    provider_kind,
                    provider_model,
                    correlation_id,
                    context,
                    policy,
                    descriptor,
                    disclosure_schema_fingerprint,
                    expected_owner_principal_kind,
                    expected_owner_subject,
                    running_lease,
                    retained_origin,
                    outcome,
                },
            )))
        })
    }
}
