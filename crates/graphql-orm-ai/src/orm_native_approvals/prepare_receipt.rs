//! Persisting and authorizing closed no-effect receipts for prepared native approvals.

use super::{
    AiNativeToolControlKind, AiNativeToolControlReceipt, AiPreparedNativeApproval,
    PreparedNativeApprovalReceipt, StoredNativeControlReceipt, native_receipt_hash,
};
use crate::{AiRunLease, ModelInputBlock};

impl crate::OrmAiConsequentialToolCallService {
    /// Persists and authorizes the closed no-effect reply for a prepared native call.
    ///
    /// This does not publish an approval or execute the action. It keeps the
    /// run active until the real provider turn and its usage have settled.
    /// Exact retries reopen the stored receipt and recheck current egress.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale ownership, changed callback/route bindings,
    /// unavailable protection, denied current access or egress, or failed durable
    /// receipt/audit persistence. A rejected receipt must not reach the provider.
    pub async fn prepare_native_approval_receipt(
        &self,
        lease: &AiRunLease,
        prepared: &AiPreparedNativeApproval,
        route: &crate::AiToolResultEgressRoute,
    ) -> Result<AiNativeToolControlReceipt, crate::AiError> {
        use crate::persistence::{AiSessionRecord, AiToolCallRecord};
        use crate::{AiDataSourceRef, AiError, AiScope, AiSourceTrust, DataClassification};
        if prepared.lease.run_id() != lease.run_id()
            || prepared.lease.session_id() != lease.session_id()
            || prepared.lease.attempt_id() != lease.attempt_id()
            || prepared.lease.lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        route.validate()?;
        let tools = self.application_tools();
        let run_service = tools.run_service();
        let candidate = run_service
            .load_prepared_native_approval(lease, prepared.tool_call_id)
            .await?;
        let call = AiToolCallRecord::find_by_id(run_service.custody_database(), &candidate.id)
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::Conflict)?;
        let session =
            AiSessionRecord::find_by_id(run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|_| AiError::PersistenceFailed)?
                .ok_or(AiError::Conflict)?;
        if call.provider_call_id != prepared.provider_call_id {
            return Err(AiError::Conflict);
        }
        let scope = AiScope {
            kind: session.scope_kind,
            id: session.scope_id,
            tenant_id: session.tenant_id,
        };
        let current = tools.current_access(lease, &scope).await?;
        let policy = tools
            .runtime()
            .content_protection_policy_resolver()
            .resolve(current.principal(), &scope)
            .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }
        let kind = AiNativeToolControlKind::ApprovalPending;
        let output = kind.model_value();
        let callback_binding = serde_json::json!({
            "providerCallId": call.provider_call_id,
            "toolId": call.tool_id,
            "output": output,
        });
        let source = AiDataSourceRef {
            kind: "native_tool_control_receipt".to_owned(),
            reference: format!(
                "v1:{}:{}",
                candidate.id,
                native_receipt_hash(&callback_binding)?
            ),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::TrustedRuntime,
        };
        let expected_manifest = route.subscription_wait_manifest(
            scope.clone(),
            lease.session_id(),
            lease.run_id(),
            call.provider_kind.as_ref().ok_or(AiError::Conflict)?,
            call.provider_model.as_ref().ok_or(AiError::Conflict)?,
            source,
            u64::try_from(
                serde_json::to_vec(&callback_binding)
                    .map_err(|_| AiError::PersistenceFailed)?
                    .len(),
            )
            .map_err(|_| AiError::PersistenceFailed)?,
        );
        let protection_context = || crate::ContentProtectionContext {
            entity: "graphql_orm_ai_native_approval_candidates".to_owned(),
            row_id: candidate.id.to_string(),
            field: "protected_control_receipt".to_owned(),
            scope: scope.clone(),
        };
        let existing = if let Some(protected) = &candidate.protected_control_receipt {
            let value = tools.open(&policy, protection_context(), protected).await?;
            if candidate.control_receipt_hash.as_deref()
                != Some(native_receipt_hash(&value)?.as_str())
            {
                return Err(AiError::Conflict);
            }
            let stored: StoredNativeControlReceipt =
                serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
            if stored.format_version != 1
                || stored.provider_call_id != call.provider_call_id
                || stored.tool_id != call.tool_id
                || stored.egress_manifest != expected_manifest
                || Some(stored.egress_decision_id) != candidate.control_egress_decision_id
                || candidate.control_egress_manifest_hash.as_deref()
                    != Some(stored.egress_manifest.stable_hash().as_str())
            {
                return Err(AiError::Conflict);
            }
            Some(stored)
        } else {
            if candidate.control_receipt_hash.is_some()
                || candidate.control_egress_decision_id.is_some()
                || candidate.control_egress_manifest_hash.is_some()
            {
                return Err(AiError::Conflict);
            }
            None
        };
        let decision = tools
            .runtime()
            .authorize_egress(lease.principal_reference(), &expected_manifest)
            .await?;
        tools
            .egress_audit()
            .record(&expected_manifest, &decision)
            .await?;
        decision.authorize(&expected_manifest)?;
        let stored = existing.unwrap_or_else(|| StoredNativeControlReceipt {
            format_version: 1,
            provider_call_id: call.provider_call_id.clone(),
            tool_id: call.tool_id.clone(),
            egress_manifest: expected_manifest.clone(),
            egress_decision_id: decision.id.0,
        });
        let value = serde_json::to_value(&stored).map_err(|_| AiError::PersistenceFailed)?;
        let protected_receipt = if let Some(protected) = candidate.protected_control_receipt {
            protected
        } else {
            tools
                .protect(&policy, protection_context(), value.clone())
                .await?
        };
        let lease = run_service
            .persist_native_approval_receipt(
                lease,
                prepared.tool_call_id,
                PreparedNativeApprovalReceipt {
                    protected_receipt,
                    receipt_hash: native_receipt_hash(&value)?,
                    egress_decision_id: stored.egress_decision_id,
                    egress_manifest_hash: expected_manifest.stable_hash(),
                },
            )
            .await?;
        Ok(AiNativeToolControlReceipt {
            tool_call_id: prepared.tool_call_id,
            provider_call_id: call.provider_call_id.clone(),
            kind,
            model_input: ModelInputBlock::ToolResult {
                call_id: call.provider_call_id,
                tool_id: call.tool_id,
                output,
            },
            egress_manifest: expected_manifest,
            lease,
        })
    }
}
