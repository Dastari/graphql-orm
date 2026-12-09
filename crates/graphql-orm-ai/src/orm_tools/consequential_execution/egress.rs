use uuid::Uuid;

use crate::persistence::AiToolCallRecord;
use crate::{
    AiDataSourceRef, AiEgressCapability, AiEgressManifest, AiError, AiRunLease, AiScope,
    AiToolCallId, AiToolDescriptor, DataClassification, ModelInputBlock,
};

use super::super::consequential::OrmAiConsequentialToolCallService;
use super::super::media::RetainedDisclosure;
use super::super::types::{
    AiApplicationToolCallState, AiConsequentialToolCallOutcome, ApprovedExecutionOutcome,
};
use super::dispatch::DispatchedApprovedExecution;

pub(super) struct AuthorizedApprovedEgress {
    pub(super) call: Box<AiToolCallRecord>,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) policy: crate::AiContentProtectionPolicy,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema_fingerprint: String,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
    pub(super) running_lease: AiRunLease,
    pub(super) provider_response_id: Option<String>,
    pub(super) model_output: serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(super) policy_version: Option<String>,
    pub(super) authorization_digest: Option<String>,
    pub(super) audit_ref: Option<String>,
    pub(super) retained: Option<RetainedDisclosure>,
    pub(super) manifest: AiEgressManifest,
    pub(super) state: AiApplicationToolCallState,
    pub(super) model_input: Option<ModelInputBlock>,
    pub(super) decision_id: Option<Uuid>,
    pub(super) manifest_hash: Option<String>,
    pub(super) authorization_code: String,
}

pub(super) enum AuthorizedApprovedEgressStep {
    Authorized(Box<AuthorizedApprovedEgress>),
    Recovery(AiConsequentialToolCallOutcome),
}

impl OrmAiConsequentialToolCallService {
    pub(super) fn authorize_approved_result_egress<'a>(
        &'a self,
        tool_call_id: AiToolCallId,
        dispatched: DispatchedApprovedExecution,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<AuthorizedApprovedEgressStep, AiError>> + 'a>,
    > {
        Box::pin(async move {
            let DispatchedApprovedExecution {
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
            } = dispatched;
            let ApprovedExecutionOutcome {
                model_output,
                classification,
                source_trust,
                failure_code,
                policy_version,
                authorization_digest,
                audit_ref,
            } = outcome;
            let provider_response_id = call.provider_response_id.clone();
            let output_bytes = match serde_json::to_vec(&model_output) {
                Ok(output) => output,
                Err(_) => {
                    return Ok(AuthorizedApprovedEgressStep::Recovery(
                        crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await?,
                    ));
                }
            };
            if output_bytes.len() > self.application_tools.limits.maximum_model_output_bytes {
                return Ok(AuthorizedApprovedEgressStep::Recovery(
                    crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await?,
                ));
            }
            let retained = if failure_code.is_none()
                && (descriptor.result_media.is_some()
                    || classification >= DataClassification::Restricted)
            {
                let Some(origin) = retained_origin.as_ref() else {
                    return Ok(AuthorizedApprovedEgressStep::Recovery(
                        crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await?,
                    ));
                };
                let retained = Box::pin(self.application_tools.retain_disclosure_source(
                    &running_lease,
                    &descriptor,
                    origin,
                    &context,
                    &policy,
                    &model_output,
                    &disclosure_schema_fingerprint,
                    classification,
                    source_trust,
                ))
                .await;
                match retained {
                    Ok(retained) => Some(retained),
                    Err(_) => {
                        return Ok(AuthorizedApprovedEgressStep::Recovery(
                            crate::orm_support::heap_future(|| {
                                self.mark_consequential_recovery(
                                    &running_lease,
                                    tool_call_id,
                                    provider_response_id,
                                )
                            })
                            .await?,
                        ));
                    }
                }
            } else {
                None
            };
            if crate::orm_support::heap_future(|| {
                self.application_tools
                    .current_access(&running_lease, &scope)
            })
            .await
            .is_err()
            {
                return Ok(AuthorizedApprovedEgressStep::Recovery(
                    crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await?,
                ));
            }
            let retained_context = if retained.is_some() {
                let reopened = crate::orm_support::heap_future(|| {
                    self.application_tools.reopen_tool_result_source(
                        &running_lease,
                        tool_call_id,
                        crate::AiToolResultDisclosurePurpose::ToolResult,
                    )
                })
                .await;
                match reopened {
                    Ok(context) => Some(context),
                    Err(_) => {
                        return Ok(AuthorizedApprovedEgressStep::Recovery(
                            crate::orm_support::heap_future(|| {
                                self.mark_consequential_recovery(
                                    &running_lease,
                                    tool_call_id,
                                    provider_response_id,
                                )
                            })
                            .await?,
                        ));
                    }
                }
            } else {
                None
            };
            let Some(outbound_bytes) = output_bytes
                .len()
                .checked_add(call.provider_call_id.len())
                .and_then(|bytes| bytes.checked_add(descriptor.id.as_str().len()))
            else {
                return Ok(AuthorizedApprovedEgressStep::Recovery(
                    crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await?,
                ));
            };
            let estimated_bytes = match u64::try_from(outbound_bytes) {
                Ok(bytes) => bytes,
                Err(_) => {
                    return Ok(AuthorizedApprovedEgressStep::Recovery(
                        crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await?,
                    ));
                }
            };
            let manifest = AiEgressManifest {
                provider_profile_id: route.provider_profile_id,
                provider_kind,
                model: provider_model,
                destination: route.destination,
                destination_trust: route.destination_trust,
                capability: AiEgressCapability::ToolResult,
                scope: scope.clone(),
                session_id: Some(running_lease.session_id()),
                run_id: Some(running_lease.run_id()),
                sources: vec![
                    retained_context
                        .as_ref()
                        .map(|source| source.data_source())
                        .unwrap_or_else(|| AiDataSourceRef {
                            kind: "application_tool_result".to_owned(),
                            reference: tool_call_id.0.to_string(),
                            classification,
                            trust: source_trust,
                        }),
                ],
                estimated_bytes,
                estimated_tokens: 0,
                attachment_count: 0,
                purpose: route.purpose,
                retention: route.retention,
                residency: route.residency,
                policy_version: route.policy_version,
                consent_reference: route.consent_reference,
            };
            let decision_result = if let Some(source) = &retained_context {
                crate::orm_support::heap_future(|| {
                    self.application_tools.runtime.authorize_tool_source_egress(
                        running_lease.principal_reference(),
                        &manifest,
                        std::slice::from_ref(source),
                    )
                })
                .await
            } else {
                crate::orm_support::heap_future(|| {
                    self.application_tools
                        .runtime
                        .authorize_egress(running_lease.principal_reference(), &manifest)
                })
                .await
            };
            let decision = match decision_result {
                Ok(decision) => decision,
                Err(_) => {
                    return Ok(AuthorizedApprovedEgressStep::Recovery(
                        crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await?,
                    ));
                }
            };
            let audit_result = crate::orm_support::heap_future(|| {
                self.application_tools
                    .egress_audit
                    .record(&manifest, &decision)
            })
            .await;
            let (state, model_input, decision_id, manifest_hash, authorization_code) =
                if audit_result.is_err() {
                    (
                        AiApplicationToolCallState::EgressAuditFailed,
                        None,
                        None,
                        None,
                        "egress_audit_failed".to_owned(),
                    )
                } else if decision.authorize(&manifest).is_err() {
                    (
                        AiApplicationToolCallState::EgressDenied,
                        None,
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        "egress_denied".to_owned(),
                    )
                } else {
                    (
                        if failure_code.is_some() {
                            AiApplicationToolCallState::ExecutionFailed
                        } else {
                            AiApplicationToolCallState::Completed
                        },
                        Some(ModelInputBlock::ToolResult {
                            call_id: call.provider_call_id.clone(),
                            tool_id: descriptor.id.as_str().to_owned(),
                            output: model_output.clone(),
                        }),
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        failure_code
                            .map_or_else(|| "allowed".to_owned(), |code| code.as_str().to_owned()),
                    )
                };
            Ok(AuthorizedApprovedEgressStep::Authorized(Box::new(
                AuthorizedApprovedEgress {
                    call,
                    scope,
                    correlation_id,
                    policy,
                    descriptor,
                    disclosure_schema_fingerprint,
                    expected_owner_principal_kind,
                    expected_owner_subject,
                    running_lease,
                    provider_response_id,
                    model_output,
                    classification,
                    failure_code,
                    policy_version,
                    authorization_digest,
                    audit_ref,
                    retained,
                    manifest,
                    state,
                    model_input,
                    decision_id,
                    manifest_hash,
                    authorization_code,
                },
            )))
        })
    }
}
