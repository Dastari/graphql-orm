//! Broker result protection, terminal lifecycle event encoding, and fenced finish persistence.

use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::PreparedToolCallFinish;
use crate::persistence::AiSessionRecord;
use crate::{AiError, AiProviderToolCall, AiRunLease, AiToolCallId, DataClassification};

use super::super::super::application::OrmAiApplicationToolCallService;
use super::super::super::support::{classification_value, protection_context};
use super::super::super::types::{AiApplicationToolCallContext, AiPersistedApplicationToolCall};
use super::egress::BrokerResultEgress;

pub(super) struct BrokerCallFinishInput<'a> {
    pub(super) id: AiToolCallId,
    pub(super) provider_call_key: String,
    pub(super) provider_call: &'a AiProviderToolCall,
    pub(super) session: AiSessionRecord,
    pub(super) policy: &'a crate::AiContentProtectionPolicy,
    pub(super) context: AiApplicationToolCallContext,
    pub(super) model_output: serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) policy_version: Option<String>,
    pub(super) authorization_state_digest: Option<String>,
    pub(super) disclosure_fingerprint: String,
    pub(super) application_audit_ref: Option<String>,
    pub(super) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(super) egress: BrokerResultEgress,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn finish_capability_broker_call(
        &self,
        lease: &AiRunLease,
        input: BrokerCallFinishInput<'_>,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let BrokerCallFinishInput {
            id,
            provider_call_key,
            provider_call,
            session,
            policy,
            context,
            model_output,
            classification,
            policy_version,
            authorization_state_digest,
            disclosure_fingerprint,
            application_audit_ref,
            failure_code,
            egress:
                BrokerResultEgress {
                    manifest,
                    final_state,
                    model_input,
                    decision_id,
                    manifest_hash,
                    final_authorization_code,
                },
        } = input;

        let protected_result = self
            .protect(
                policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                model_output,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let terminal_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
            "state": final_state.as_str(),
        });
        let protected_event = self
            .protect(
                policy,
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
                policy,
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
                lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: final_state.as_str().to_owned(),
                    protected_result,
                    authorization_code: final_authorization_code,
                    authorization_policy_version: policy_version,
                    authorization_state_digest,
                    disclosure_schema_fingerprint: disclosure_fingerprint,
                    result_classification: classification_value(classification).to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref,
                    event_id,
                    inbox_event_id,
                    protected_event,
                    protected_inbox_event,
                    correlation_id: context.correlation_id,
                    expected_provider_call_key: provider_call_key,
                    expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: context.scope.kind,
                    expected_scope_id: context.scope.id,
                    expected_tenant_id: context.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedApplicationToolCall {
            id,
            provider_call_id: provider_call.call_id().to_owned(),
            state: final_state,
            model_input,
            egress_manifest: decision_id.map(|_| manifest),
            failure_code,
            lease: renewed,
        })
    }
}
