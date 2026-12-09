//! Pausing later consequential native callbacks while a turn awaits approval.

use super::{
    AiNativeToolControlKind, AiNativeToolControlReceipt, AiPreparedNativeApproval,
    PreparedNativeApprovalReceipt, PreparedNativeBlockedReceipt, native_receipt_hash,
};
use crate::orm_runs::PreparedToolLifecycleEvent;
use crate::{AiRunLease, AiToolCallId, ModelInputBlock};

impl crate::OrmAiConsequentialToolCallService {
    /// Replies without executing a later mutation while this native turn awaits approval.
    ///
    /// The closed reply has its own durable call/step and egress evidence. It is
    /// not a domain result, a second approval proposal, or permission to retry.
    ///
    /// # Errors
    ///
    /// Returns a safe error for changed authority, a read-only call, a missing
    /// exact pending candidate, denied egress, or failed protection/persistence.
    pub async fn pause_native_consequential_call(
        &self,
        lease: &AiRunLease,
        provider_result: &crate::AiProviderCallResult,
        context: crate::AiApplicationToolCallContext,
        pending: &AiPreparedNativeApproval,
        route: &crate::AiToolResultEgressRoute,
    ) -> Result<AiNativeToolControlReceipt, crate::AiError> {
        use crate::{AiDataSourceRef, AiError, AiSourceTrust, DataClassification};
        if pending.lease.run_id() != lease.run_id()
            || pending.lease.attempt_id() != lease.attempt_id()
            || pending.lease.lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        route.validate()?;
        let tools = self.application_tools();
        let (call, policy) = tools
            .prepare_native_blocked_call(lease, provider_result, context)
            .await?;
        let scope = policy.scope.clone();
        let kind = AiNativeToolControlKind::ConsequentialCallsPaused;
        let output = kind.model_value();
        let model_input = ModelInputBlock::ToolResult {
            call_id: call.provider_call_id.clone(),
            tool_id: call.tool_id.clone(),
            output: output.clone(),
        };
        let binding = serde_json::to_value(&model_input).map_err(|_| AiError::PersistenceFailed)?;
        let manifest = route.subscription_wait_manifest(
            scope.clone(),
            lease.session_id(),
            lease.run_id(),
            &call.provider_kind,
            &call.provider_model,
            AiDataSourceRef {
                kind: "native_tool_control_receipt".to_owned(),
                reference: format!("v1:{}:{}", call.id, native_receipt_hash(&binding)?),
                classification: DataClassification::Internal,
                trust: AiSourceTrust::TrustedRuntime,
            },
            u64::try_from(
                serde_json::to_vec(&binding)
                    .map_err(|_| AiError::PersistenceFailed)?
                    .len(),
            )
            .map_err(|_| AiError::PersistenceFailed)?,
        );
        let decision = tools
            .runtime()
            .authorize_egress(lease.principal_reference(), &manifest)
            .await?;
        tools.egress_audit().record(&manifest, &decision).await?;
        decision.authorize(&manifest)?;
        let plaintext = serde_json::json!({
            "formatVersion": 1,
            "kind": "ConsequentialCallsPaused",
            "pendingToolCallId": pending.tool_call_id,
            "modelInput": model_input,
            "egressManifest": manifest,
            "egressDecisionId": decision.id,
        });
        let receipt_hash = native_receipt_hash(&plaintext)?;
        let protected_receipt = tools
            .protect(
                &policy,
                crate::ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: call.id.to_string(),
                    field: "protected_result".to_owned(),
                    scope: scope.clone(),
                },
                plaintext,
            )
            .await?;
        let event_id = uuid::Uuid::new_v4();
        let inbox_event_id = uuid::Uuid::new_v4();
        let event = serde_json::json!({"toolCallId": call.id, "runId": lease.run_id(), "state": "control_blocked"});
        let protected_event = tools
            .protect(
                &policy,
                crate::ContentProtectionContext {
                    entity: "graphql_orm_ai_session_events".to_owned(),
                    row_id: event_id.to_string(),
                    field: "protected_payload".to_owned(),
                    scope: scope.clone(),
                },
                event.clone(),
            )
            .await?;
        let protected_inbox_event = tools
            .protect(
                &policy,
                crate::ContentProtectionContext {
                    entity: "graphql_orm_ai_inbox_events".to_owned(),
                    row_id: inbox_event_id.to_string(),
                    field: "protected_payload".to_owned(),
                    scope,
                },
                event,
            )
            .await?;
        let tool_call_id = AiToolCallId(call.id);
        let provider_call_id = call.provider_call_id.clone();
        let lease = tools
            .run_service()
            .persist_blocked_native_call(
                lease,
                call,
                PreparedNativeBlockedReceipt {
                    candidate_id: pending.tool_call_id,
                    receipt: PreparedNativeApprovalReceipt {
                        protected_receipt,
                        receipt_hash,
                        egress_decision_id: decision.id.0,
                        egress_manifest_hash: manifest.stable_hash(),
                    },
                    disclosure_schema_fingerprint: native_receipt_hash(&serde_json::json!({
                        "schema": "graphql-orm-ai/native-control/v1", "closedOutput": output,
                    }))?,
                    event: PreparedToolLifecycleEvent {
                        event_id,
                        inbox_event_id,
                        protected_event,
                        protected_inbox_event,
                    },
                },
            )
            .await?;
        Ok(AiNativeToolControlReceipt {
            tool_call_id,
            provider_call_id,
            kind,
            model_input,
            egress_manifest: manifest,
            lease,
        })
    }
}
