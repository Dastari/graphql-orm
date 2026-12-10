//! Protected tool/approval evidence and persisted egress-decision verification
//! for supervised tool-batch checkpoints.

use graphql_orm::graphql::errors::OrmPublicError;

use super::continuation::VerifiedSupervisedBatch;
use super::records::VerifiedSupervisedBatchRecords;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_support::map_orm;
use crate::persistence::AiEgressEventRecord;
use crate::{
    AiContentProtectionPolicy, AiError, AiRunLease, AiScope, ContentProtectionContext,
    ModelInputBlock,
};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_supervised_batch_evidence(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        batch: &VerifiedSupervisedBatch,
        records: &VerifiedSupervisedBatchRecords,
    ) -> Result<(), AiError> {
        let tool = &batch.completed_tool;
        let provider_tool = &batch.provider_tool;
        let call = &batch.call;
        let approval = &records.approval;
        let Some(ModelInputBlock::ToolResult { output, .. }) = batch.continuation.input().first()
        else {
            return Err(AiError::Conflict);
        };
        let transfer = batch
            .continuation
            .transfers()
            .first()
            .ok_or(AiError::Conflict)?;
        let arguments = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: tool.id.to_string(),
                    field: "protected_arguments".to_owned(),
                    scope: scope.clone(),
                },
                call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let result = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: tool.id.to_string(),
                    field: "protected_result".to_owned(),
                    scope: scope.clone(),
                },
                call.protected_result.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let resources = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_approvals".to_owned(),
                    row_id: approval.id.to_string(),
                    field: "protected_resource_bindings".to_owned(),
                    scope: scope.clone(),
                },
                approval
                    .protected_resource_bindings
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let mut resources: Vec<crate::AiApprovalResourceBinding> =
            serde_json::from_value(resources).map_err(|_| AiError::PersistenceFailed)?;
        let preview_value = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_approvals".to_owned(),
                    row_id: approval.id.to_string(),
                    field: "protected_action_preview".to_owned(),
                    scope: scope.clone(),
                },
                approval
                    .protected_action_preview
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let preview: crate::AiCanonicalActionPreview =
            serde_json::from_value(preview_value).map_err(|_| AiError::PersistenceFailed)?;
        resources.sort();
        let mut preview_targets = preview.targets.clone();
        preview_targets.sort();
        if arguments != provider_tool.arguments
            || result != *output
            || preview.stable_hash() != approval.action_preview_hash
            || resources != preview_targets
        {
            return Err(AiError::Conflict);
        }
        let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
        let event =
            AiEgressEventRecord::find_by_id(self.run_service.custody_database(), &decision_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if event.run_id != Some(lease.run_id().0)
            || event.principal_subject != lease.principal_reference().subject
            || event.scope_kind != scope.kind
            || event.scope_id != scope.id
            || event.manifest_hash != records.manifest_hash
            || event.destination != transfer.destination
            || event.capability != "tool_result"
            || event.classification != records.classification
            || event.outcome != "allow"
            || u64::try_from(event.estimated_bytes).ok() != Some(transfer.estimated_bytes)
            || u64::try_from(event.estimated_tokens).ok() != Some(transfer.estimated_tokens)
        {
            return Err(AiError::EgressDenied);
        }
        Ok(())
    }
}
