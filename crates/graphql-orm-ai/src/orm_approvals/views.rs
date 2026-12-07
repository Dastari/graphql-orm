use std::collections::HashMap;

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::service::OrmAiApprovalService;
use super::support::{principal_tenant_permits, valid_safe_reference};
use super::types::HIGH_IMPACT_RISK;
use crate::orm_support::{content_context, map_orm, record_scope};
use crate::persistence::{AiApprovalRecord, AiRunRecord, AiSessionRecord, AiToolCallRecord};
use crate::{
    AiApprovalAccessEvidence, AiApprovalAction, AiApprovalId, AiApprovalView,
    AiCanonicalActionPreview, AiContentProtectionPolicy, AiError, AiScope, AiSessionId,
};

impl OrmAiApprovalService {
    async fn retained_access_evidence(
        &self,
        record: &AiApprovalRecord,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
    ) -> Result<(AiApprovalAccessEvidence, bool), AiError> {
        let (preview, resources) = self
            .open_and_validate_evidence_payloads(record, scope, policy)
            .await?;
        let call = AiToolCallRecord::find_by_id(&self.database, &record.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Forbidden)?;
        let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Forbidden)?;
        Self::assemble_access_evidence(record, preview, resources, &call, &run)
    }

    async fn open_and_validate_evidence_payloads(
        &self,
        record: &AiApprovalRecord,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
    ) -> Result<
        (
            AiCanonicalActionPreview,
            Vec<crate::AiApprovalResourceBinding>,
        ),
        AiError,
    > {
        let preview: AiCanonicalActionPreview = serde_json::from_value(
            self.open_value(
                policy,
                content_context(
                    "graphql_orm_ai_approvals",
                    record.id,
                    "protected_action_preview",
                    scope,
                ),
                record
                    .protected_action_preview
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?,
        )
        .map_err(|_| AiError::Forbidden)?;
        let resources: Vec<crate::AiApprovalResourceBinding> = serde_json::from_value(
            self.open_value(
                policy,
                content_context(
                    "graphql_orm_ai_approvals",
                    record.id,
                    "protected_resource_bindings",
                    scope,
                ),
                record
                    .protected_resource_bindings
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?,
        )
        .map_err(|_| AiError::Forbidden)?;
        crate::approvals::validate_preview_resources(
            &preview,
            &resources,
            &record.action_preview_hash,
        )
        .map_err(|_| AiError::Forbidden)?;
        let identities = [
            &record.binding_hash,
            &record.tool_fingerprint,
            &record.argument_hash,
            &record.principal_reference_fingerprint,
            &record.execution_target_id,
            &record.target_schema_fingerprint,
            &record.operation_name,
            &record.operation_document_hash,
            &record.result_projection_fingerprint,
            &record.disclosure_schema_fingerprint,
            &record.policy_version,
            &record.authorization_state_digest,
        ];
        if record.id.is_nil()
            || record.tool_call_id.is_nil()
            || identities.iter().any(|value| !valid_safe_reference(value))
        {
            return Err(AiError::Forbidden);
        }
        Ok((preview, resources))
    }

    fn assemble_access_evidence(
        record: &AiApprovalRecord,
        preview: AiCanonicalActionPreview,
        resources: Vec<crate::AiApprovalResourceBinding>,
        call: &AiToolCallRecord,
        run: &AiRunRecord,
    ) -> Result<(AiApprovalAccessEvidence, bool), AiError> {
        if run.session_id != record.session_id
            || call.approval_id != Some(record.id)
            || call.tool_fingerprint != record.tool_fingerprint
            || call.argument_hash != record.argument_hash
        {
            return Err(AiError::Forbidden);
        }
        let high_impact = call.risk == HIGH_IMPACT_RISK;
        Ok((
            AiApprovalAccessEvidence {
                approval_id: AiApprovalId(record.id),
                tool_call_id: crate::AiToolCallId(record.tool_call_id),
                binding_hash: record.binding_hash.clone(),
                tool_fingerprint: record.tool_fingerprint.clone(),
                argument_hash: record.argument_hash.clone(),
                principal_reference_fingerprint: record.principal_reference_fingerprint.clone(),
                execution_target_id: record.execution_target_id.clone(),
                target_schema_fingerprint: record.target_schema_fingerprint.clone(),
                operation_name: record.operation_name.clone(),
                operation_document_hash: record.operation_document_hash.clone(),
                result_projection_fingerprint: record.result_projection_fingerprint.clone(),
                disclosure_schema_fingerprint: record.disclosure_schema_fingerprint.clone(),
                policy_version: record.policy_version.clone(),
                authorization_state_digest: record.authorization_state_digest.clone(),
                resources,
                preview,
            },
            high_impact,
        ))
    }

    pub(super) async fn visible_context(
        &self,
        principal: &AuthPrincipal,
        approval: &AiApprovalRecord,
        action: AiApprovalAction,
    ) -> Result<
        (
            AiScope,
            AiContentProtectionPolicy,
            AiApprovalAccessEvidence,
            bool,
        ),
        AiError,
    > {
        let session = AiSessionRecord::find_by_id(&self.database, &approval.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting" || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !principal_tenant_permits(principal, &scope)
            || !self
                .access_policy
                .can_access_approval(principal, &scope, AiSessionId(session.id), action)
                .await
        {
            return Err(AiError::NotFound);
        }
        let policy = self.protection_policy(principal, &scope).await?;
        let (evidence, high_impact) = self
            .retained_access_evidence(approval, &scope, &policy)
            .await?;
        if !self
            .access_policy
            .can_access_bound_approval(
                principal,
                &scope,
                AiSessionId(session.id),
                action,
                &evidence,
            )
            .await
        {
            return Err(AiError::NotFound);
        }
        Ok((scope, policy, evidence, high_impact))
    }

    fn build_view(
        &self,
        record: &AiApprovalRecord,
        evidence: &AiApprovalAccessEvidence,
        high_impact: bool,
    ) -> Result<AiApprovalView, AiError> {
        let preview =
            serde_json::to_value(evidence.preview()).map_err(|_| AiError::PersistenceFailed)?;
        let state = if matches!(
            record.state.as_str(),
            "pending" | "approved" | "resume_claimed"
        ) && record.expires_at <= self.clock.now().unix_timestamp()
        {
            "expired".to_owned()
        } else {
            record.state.clone()
        };
        // Report the requirement a decision will actually enforce, including
        // for a HighImpact approval staged before step-up was forced.
        let recent_mfa_required = record.recent_mfa_required || high_impact;
        Ok(AiApprovalView {
            id: record.id,
            tool_call_id: record.tool_call_id,
            session_id: record.session_id,
            canonical_preview: async_graphql::Json(preview),
            state,
            recent_mfa_required,
            approver_subject: record.approver_subject.clone(),
            created_at: record.created_at,
            expires_at: record.expires_at,
            decided_at: record.decided_at,
            consumed_at: record.consumed_at,
            row_version: record.row_version,
        })
    }

    pub(super) async fn view(
        &self,
        principal: &AuthPrincipal,
        record: &AiApprovalRecord,
    ) -> Result<AiApprovalView, AiError> {
        let (_, _, evidence, high_impact) = self
            .visible_context(principal, record, AiApprovalAction::Read)
            .await?;
        self.build_view(record, &evidence, high_impact)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn view_in_authorized_session(
        &self,
        principal: &AuthPrincipal,
        authorized_session_id: AiSessionId,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        record: &AiApprovalRecord,
        calls_by_id: &HashMap<Uuid, AiToolCallRecord>,
        runs_by_id: &HashMap<Uuid, AiRunRecord>,
    ) -> Result<AiApprovalView, AiError> {
        if record.session_id != authorized_session_id.0 {
            return Err(AiError::Forbidden);
        }
        let (preview, resources) = self
            .open_and_validate_evidence_payloads(record, scope, policy)
            .await?;
        let call = calls_by_id
            .get(&record.tool_call_id)
            .ok_or(AiError::Forbidden)?;
        let run = runs_by_id.get(&call.run_id).ok_or(AiError::Forbidden)?;
        let (evidence, high_impact) =
            Self::assemble_access_evidence(record, preview, resources, call, run)?;
        if !self
            .access_policy
            .can_access_bound_approval(
                principal,
                scope,
                AiSessionId(record.session_id),
                AiApprovalAction::Read,
                &evidence,
            )
            .await
        {
            return Err(AiError::NotFound);
        }
        self.build_view(record, &evidence, high_impact)
    }
}
