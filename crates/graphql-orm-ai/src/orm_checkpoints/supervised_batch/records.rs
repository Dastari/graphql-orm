//! Persisted tool-call, run-step, and consumed-approval record validation for
//! supervised tool-batch checkpoints.

use graphql_orm::graphql::errors::OrmPublicError;

use super::continuation::VerifiedSupervisedBatch;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{canonical_json_hash, classification_value};
use crate::orm_support::map_orm;
use crate::persistence::{AiApprovalRecord, AiRunStepRecord};
use crate::{AiError, AiRunLease};

pub(super) struct VerifiedSupervisedBatchRecords {
    pub(super) approval: AiApprovalRecord,
    pub(super) manifest_hash: String,
    pub(super) classification: &'static str,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_supervised_batch_records(
        &self,
        lease: &AiRunLease,
        batch: &VerifiedSupervisedBatch,
    ) -> Result<VerifiedSupervisedBatchRecords, AiError> {
        let tool = &batch.completed_tool;
        let provider_tool = &batch.provider_tool;
        let call = &batch.call;
        let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let approval =
            AiApprovalRecord::find_by_id(self.run_service.custody_database(), &batch.approval_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let transfer = batch
            .continuation
            .transfers()
            .first()
            .ok_or(AiError::Conflict)?;
        let manifest_hash = transfer.stable_hash();
        let classification = classification_value(transfer.maximum_classification());
        let expected_turn_index = i64::from(
            batch
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        if call.run_id != lease.run_id().0
            || call.lease_generation != batch.lease_generation
            || call.provider_call_id != provider_tool.call_id
            || call.provider_kind.as_deref() != Some(batch.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(batch.provider_model.as_str())
            || call.provider_response_id.as_deref() != Some(batch.provider_response_id.as_str())
            || call.budget_reservation_id != Some(batch.budget_reservation_id)
            || call.provider_turn_index != expected_turn_index
            || call.tool_call_index != 0
            || call.tool_id != provider_tool.tool_id
            || call.tool_fingerprint != provider_tool.tool_fingerprint
            || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
            || !matches!(
                call.risk.as_str(),
                "low_risk_write" | "non_idempotent_write" | "high_impact"
            )
            || call.approval_id != Some(batch.approval_id)
            || call.state != tool.state
            || !matches!(call.state.as_str(), "completed" | "execution_failed")
            || call.result_egress_manifest_hash.as_deref() != Some(manifest_hash.as_str())
            || call.result_egress_decision_id.is_none()
            || call.authorization_code.is_none()
            || call.disclosure_schema_fingerprint.is_none()
            || call.result_classification.as_deref() != Some(classification)
            || (call.state == "completed"
                && (call.authorization_policy_version.is_none()
                    || call.authorization_state_digest.is_none()))
            || call.completed_at.is_none()
            || call.correlation_id.as_deref() != Some(batch.correlation_id.as_str())
            || step.run_id != lease.run_id().0
            || step.lease_generation != batch.lease_generation
            || step.state != call.state
            || step.finished_at.is_none()
            || approval.tool_call_id != call.id
            || approval.session_id != lease.session_id().0
            || approval.argument_hash != call.argument_hash
            || approval.tool_fingerprint != call.tool_fingerprint
            || approval.state != "consumed"
            || approval.maximum_uses != 1
            || approval.consumed_uses != 1
            || approval.consumed_at.is_none()
            || approval.decided_at.is_none()
            || approval
                .approver_subject
                .as_deref()
                .is_none_or(str::is_empty)
            || approval.binding_hash.len() != 64
            || approval.action_preview_hash.len() != 64
            || approval.policy_version.trim().is_empty()
            || approval.authorization_state_digest.trim().is_empty()
            || approval.binding_hash != batch.approval_binding_hash
            || approval.action_preview_hash != batch.approval_action_preview_hash
            || approval.policy_version != batch.approval_policy_version
            || approval.authorization_state_digest != batch.approval_authorization_state_digest
            || call.authorization_policy_version.as_deref()
                != Some(approval.policy_version.as_str())
            || call.authorization_state_digest.as_deref()
                != Some(approval.authorization_state_digest.as_str())
            || approval.principal_reference_fingerprint
                != crate::AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        Ok(VerifiedSupervisedBatchRecords {
            approval,
            manifest_hash,
            classification,
        })
    }
}
