//! Terminal failure protection, event persistence, and fenced run-lease completion.

use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::PreparedToolCallFinish;
use crate::{AiError, AiRunLease};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{protection_context, safe_failure_disclosure_fingerprint};
use super::super::types::{AiApplicationToolCallState, AiPersistedApplicationToolCall};
use super::egress::EvaluatedUnexecutedFailureEgress;
use super::prepare::PreparedUnexecutedFailure;

impl OrmAiApplicationToolCallService {
    pub(super) async fn finish_unexecuted_failure(
        &self,
        active_lease: AiRunLease,
        prepared: PreparedUnexecutedFailure<'_>,
        evaluated: EvaluatedUnexecutedFailureEgress,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let PreparedUnexecutedFailure {
            context,
            provider_call,
            code,
            owner_principal_kind,
            owner_subject,
            policy,
            id,
            provider_call_key,
            argument_hash: _,
        } = prepared;
        let EvaluatedUnexecutedFailureEgress {
            output,
            manifest,
            state,
            model_input,
            decision_id,
            manifest_hash,
        } = evaluated;
        let protected_result = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                output,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let terminal_payload = json!({
            "toolCallId": id.0,
            "runId": active_lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
            "state": state.as_str(),
            "code": code.as_str(),
        });
        let protected_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload.clone(),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload,
            )
            .await?;
        let renewed = self
            .run_service
            .finish_tool_call(
                &active_lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: state.as_str().to_owned(),
                    protected_result,
                    authorization_code: if state == AiApplicationToolCallState::EgressAuditFailed {
                        "egress_audit_failed".to_owned()
                    } else {
                        code.as_str().to_owned()
                    },
                    authorization_policy_version: None,
                    authorization_state_digest: None,
                    disclosure_schema_fingerprint: safe_failure_disclosure_fingerprint(),
                    result_classification: "public".to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref: None,
                    event_id,
                    inbox_event_id,
                    protected_event,
                    protected_inbox_event,
                    correlation_id: context.correlation_id,
                    expected_provider_call_key: provider_call_key,
                    expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    expected_owner_principal_kind: owner_principal_kind,
                    expected_owner_subject: owner_subject,
                    expected_scope_kind: context.scope.kind,
                    expected_scope_id: context.scope.id,
                    expected_tenant_id: context.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedApplicationToolCall {
            id,
            provider_call_id: provider_call.call_id().to_owned(),
            state,
            model_input,
            egress_manifest: decision_id.map(|_| manifest),
            failure_code: Some(code),
            lease: renewed,
        })
    }
}
