//! Fenced broker tool-call start protection and durable lifecycle initialization.

use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::{PreparedToolCallStart, PreparedToolLifecycleEvent};
use crate::{AiError, AiProviderCallResult, AiRunLease, AiToolCallId};

use super::super::super::application::OrmAiApplicationToolCallService;
use super::super::super::support::{canonical_json_hash, protection_context, provider_call_key};
use super::super::super::types::AiApplicationToolCallContext;
use super::admission::AdmittedBrokerCall;

pub(super) struct StartedBrokerCall {
    pub(super) id: AiToolCallId,
    pub(super) provider_call_key: String,
    pub(super) active_lease: AiRunLease,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn start_capability_broker_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
        admitted: &AdmittedBrokerCall<'_>,
    ) -> Result<StartedBrokerCall, AiError> {
        let provider_call = admitted.provider_call;
        let policy = &admitted.policy;
        let session = &admitted.session;

        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let protected_arguments = self
            .protect(
                policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
        });
        let protected_started_event = self
            .protect(
                policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload,
            )
            .await?;
        let active_lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index)
                        .map_err(|_| AiError::InvalidInput("invalid tool index".to_owned()))?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    protected_arguments,
                    argument_hash,
                    risk: "read_only".to_owned(),
                    idempotency_key: Some(format!("ai-tool:{provider_call_key}")),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: session.owner_principal_kind.clone(),
                    expected_owner_subject: session.owner_subject.clone(),
                    expected_scope_kind: context.scope.kind.clone(),
                    expected_scope_id: context.scope.id.clone(),
                    expected_tenant_id: context.scope.tenant_id.clone(),
                },
            )
            .await?;

        Ok(StartedBrokerCall {
            id,
            provider_call_key,
            active_lease,
        })
    }
}
