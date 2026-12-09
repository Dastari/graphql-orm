use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::PreparedToolCallFinish;
use crate::{AiApprovalId, AiError, AiToolCallId};

use super::super::consequential::OrmAiConsequentialToolCallService;
use super::super::support::{
    classification_value, protection_context, safe_failure_disclosure_fingerprint,
};
use super::super::types::{AiConsequentialToolCallOutcome, AiPersistedApplicationToolCall};
use super::egress::AuthorizedApprovedEgress;

impl OrmAiConsequentialToolCallService {
    pub(super) fn protect_and_finish_approved<'a>(
        &'a self,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        authorized: AuthorizedApprovedEgress,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<AiConsequentialToolCallOutcome, AiError>> + 'a,
        >,
    > {
        Box::pin(async move {
            let AuthorizedApprovedEgress {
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
            } = authorized;
            let protected_result = if let Some(source) = &retained {
                source.protected_result.clone()
            } else {
                match crate::orm_support::heap_future(|| {
                    self.application_tools.protect(
                        &policy,
                        protection_context(
                            "graphql_orm_ai_tool_calls",
                            tool_call_id.0,
                            "protected_result",
                            &scope,
                        ),
                        model_output,
                    )
                })
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id.clone(),
                            )
                        })
                        .await;
                    }
                }
            };
            let event_id = Uuid::new_v4();
            let inbox_event_id = Uuid::new_v4();
            let protected_event = match crate::orm_support::heap_future(|| {
                self.application_tools.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_session_events",
                        event_id,
                        "protected_payload",
                        &scope,
                    ),
                    json!({
                        "toolCallId": tool_call_id.0,
                        "runId": running_lease.run_id().0,
                        "toolId": descriptor.id.as_str(),
                        "state": state.as_str(),
                        "approvalId": approval_id.0,
                    }),
                )
            })
            .await
            {
                Ok(event) => event,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await;
                }
            };
            let protected_inbox_event = match crate::orm_support::heap_future(|| {
                self.application_tools.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_inbox_events",
                        inbox_event_id,
                        "protected_payload",
                        &scope,
                    ),
                    json!({
                        "toolCallId": tool_call_id.0,
                        "runId": running_lease.run_id().0,
                        "toolId": descriptor.id.as_str(),
                        "state": state.as_str(),
                        "approvalId": approval_id.0,
                    }),
                )
            })
            .await
            {
                Ok(event) => event,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await;
                }
            };
            let expected_provider_call_key = call.provider_call_key;
            let expected_tool_fingerprint = call.tool_fingerprint;
            let renewed = match crate::orm_support::heap_future(|| {
                self.application_tools
                    .run_service
                    .finish_tool_call_with_source(
                        &running_lease,
                        PreparedToolCallFinish {
                            id: tool_call_id.0,
                            state: state.as_str().to_owned(),
                            protected_result,
                            authorization_code,
                            authorization_policy_version: policy_version,
                            authorization_state_digest: authorization_digest,
                            disclosure_schema_fingerprint: if failure_code.is_some() {
                                safe_failure_disclosure_fingerprint()
                            } else {
                                disclosure_schema_fingerprint
                            },
                            result_classification: classification_value(classification).to_owned(),
                            result_egress_decision_id: decision_id,
                            result_egress_manifest_hash: manifest_hash,
                            application_audit_ref: audit_ref,
                            event_id,
                            inbox_event_id,
                            protected_event,
                            protected_inbox_event,
                            correlation_id,
                            expected_provider_call_key,
                            expected_tool_fingerprint,
                            expected_owner_principal_kind,
                            expected_owner_subject,
                            expected_scope_kind: scope.kind,
                            expected_scope_id: scope.id,
                            expected_tenant_id: scope.tenant_id,
                        },
                        retained.map(|source| source.protected_source),
                    )
            })
            .await
            {
                Ok(lease) => lease,
                Err(error) => {
                    return match crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await
                    {
                        Ok(outcome) => Ok(outcome),
                        Err(_) => Err(error),
                    };
                }
            };
            Ok(AiConsequentialToolCallOutcome::Persisted(Box::new(
                AiPersistedApplicationToolCall {
                    id: tool_call_id,
                    provider_call_id: call.provider_call_id,
                    state,
                    model_input,
                    egress_manifest: decision_id.map(|_| manifest),
                    failure_code,
                    lease: renewed,
                },
            )))
        })
    }
}
