//! Pre-terminal tool-call start protection and fenced row creation for unexecuted rejections.

use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::{PreparedToolCallStart, PreparedToolLifecycleEvent};
use crate::{AiError, AiProviderCallResult, AiRunLease};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::native_preflight;
use super::super::support::protection_context;
use super::prepare::PreparedUnexecutedFailure;

impl OrmAiApplicationToolCallService {
    pub(super) async fn begin_unexecuted_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        prepared: &PreparedUnexecutedFailure<'_>,
        risk: &str,
        native_preflight: bool,
    ) -> Result<AiRunLease, AiError> {
        let provider_call = prepared.provider_call;
        let protected_arguments = self
            .protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    prepared.id.0,
                    "protected_arguments",
                    &prepared.context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": prepared.id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
        });
        let protected_started_event = self
            .protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &prepared.context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &prepared.context.scope,
                ),
                started_payload,
            )
            .await?;
        self.run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: None,
                    native_preflight_refusal: native_preflight.then(|| {
                        std::sync::Arc::new(native_preflight::receipt(
                            prepared.code,
                            provider_call.tool_fingerprint(),
                            &prepared.argument_hash,
                        ))
                    }),
                    id: prepared.id.0,
                    provider_call_key: prepared.provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(prepared.context.provider_turn_index),
                    tool_call_index: i64::try_from(prepared.context.tool_call_index)
                        .map_err(|_| AiError::InvalidInput("invalid tool index".to_owned()))?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    protected_arguments,
                    argument_hash: prepared.argument_hash.clone(),
                    risk: risk.to_owned(),
                    idempotency_key: Some(format!("ai-tool:{}", prepared.provider_call_key)),
                    correlation_id: prepared.context.correlation_id.clone(),
                    causation_id: prepared.context.causation_id.clone(),
                    delegation_reference: prepared.context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: prepared.owner_principal_kind.clone(),
                    expected_owner_subject: prepared.owner_subject.clone(),
                    expected_scope_kind: prepared.context.scope.kind.clone(),
                    expected_scope_id: prepared.context.scope.id.clone(),
                    expected_tenant_id: prepared.context.scope.tenant_id.clone(),
                },
            )
            .await
    }
}
