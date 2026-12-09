//! Native approved outcome checkpoint validation.

use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;

use super::support::validate_native_approval;
use super::types::{NativeApprovedOutcome, OUTCOME_KIND, SOURCE_KIND};
use crate::orm_checkpoints::payloads::ToolResultSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_native_approvals::native_receipt_hash;
use crate::orm_support::map_orm;
use crate::persistence::{AiApprovalRecord, AiToolCallRecord};
use crate::{
    AiAgentContinuation, AiContentProtectionPolicy, AiError, AiRunLease, AiToolResultEgressRoute,
    ContentProtectionContext, ModelInputBlock,
};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_outcome(
        &self,
        lease: &AiRunLease,
        payload: &NativeApprovedOutcome,
        policy: &AiContentProtectionPolicy,
    ) -> Result<(ToolResultSnapshot, AiAgentContinuation), AiError> {
        if payload.format_version != 1 || payload.checkpoint_kind != OUTCOME_KIND {
            return Err(AiError::Conflict);
        }
        let (source_row, source_value) = self
            .open_native_checkpoint(
                lease,
                payload.source_checkpoint_id,
                SOURCE_KIND,
                &payload.source.scope,
                policy,
            )
            .await?;
        if source_row.checkpoint_hash != payload.source_checkpoint_hash
            || source_value
                != serde_json::to_value(&payload.source).map_err(|_| AiError::PersistenceFailed)?
        {
            return Err(AiError::Conflict);
        }
        let proof = self
            .validate_native_source(
                lease,
                &payload.source,
                policy,
                "finalized",
                Some(source_row.id),
                true,
            )
            .await?;
        if proof.provider.attempt_id != source_row.attempt_id
            || proof.provider.lease_generation != source_row.lease_generation
            || Some(proof.provider.budget_reservation_id) != source_row.budget_reservation_id
            || proof.provider.provider_response_id != source_row.provider_response_id
            || proof.candidate.final_approval_id != Some(payload.approval_id)
        {
            return Err(AiError::Conflict);
        }
        let tool: ToolResultSnapshot = serde_json::from_value(payload.completed_tool.clone())
            .map_err(|_| AiError::Conflict)?;
        let call = AiToolCallRecord::find_by_id(
            self.run_service.custody_database(),
            &payload.source.candidate_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        let approval =
            AiApprovalRecord::find_by_id(self.run_service.custody_database(), &payload.approval_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        validate_native_approval(lease, &proof.preparation, &call, &approval)?;
        if tool.id != call.id
            || tool.provider_call_id != call.provider_call_id
            || tool.state != call.state
            || !matches!(call.state.as_str(), "completed" | "execution_failed")
            || call.completed_at.is_none()
            || approval.state != "consumed"
            || approval.consumed_uses != 1
            || approval.consumed_at.is_none()
            || approval.binding_hash != payload.approval_binding_hash
            || approval.action_preview_hash != payload.approval_preview_hash
            || approval.policy_version != payload.approval_policy_version
            || approval.authorization_state_digest != payload.approval_authorization_state_digest
            || call.authorization_policy_version.as_deref()
                != Some(approval.policy_version.as_str())
            || call.authorization_state_digest.as_deref()
                != Some(approval.authorization_state_digest.as_str())
            || call.result_egress_manifest_hash.as_deref()
                != Some(tool.egress_manifest.stable_hash().as_str())
        {
            return Err(AiError::Conflict);
        }
        let ModelInputBlock::ToolResult {
            call_id,
            tool_id,
            output,
        } = &tool.model_input
        else {
            return Err(AiError::Conflict);
        };
        if call_id != &call.provider_call_id || tool_id != &call.tool_id {
            return Err(AiError::Conflict);
        }
        let stored = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: call.id.to_string(),
                    field: "protected_result".to_owned(),
                    scope: payload.source.scope.clone(),
                },
                call.protected_result.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        if stored != *output {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(
            payload.source.result_egress_route.clone(),
        )?;
        let original = &tool.egress_manifest;
        if !route.matches_manifest(
            original,
            lease,
            &payload.source.scope,
            proof.provider.provider_kind.as_str(),
            &proof.provider.provider_model,
        ) || original.sources.len() != 1
            || original.sources[0].kind != "application_tool_result"
            || original.sources[0].reference
                != self
                    .expected_application_source(lease, &payload.source.scope, &call, output)
                    .await?
        {
            return Err(AiError::EgressDenied);
        }
        self.validate_native_egress(
            lease,
            &payload.source.scope,
            original,
            call.result_egress_decision_id.ok_or(AiError::Conflict)?,
        )
        .await?;
        let continuation =
            AiAgentContinuation::from_checkpoint_value(payload.continuation.clone())?;
        let expected = json!({"formatVersion":1,"kind":"FrameworkApprovedToolOutcome","toolCallId":call.id,"providerCallId":call.provider_call_id,"toolId":call.tool_id,"state":call.state,"output":output});
        if payload.continuation.get("formatVersion") != Some(&json!(4))
            || continuation.input()
                != [ModelInputBlock::Json {
                    value: expected.clone(),
                }]
            || continuation.provider_response_id() != proof.provider.provider_response_id.as_deref()
            || payload.continuation.get("reasoningEffort")
                != Some(&json!(proof.provider.reasoning_effort))
            || continuation.transfers().len() != 1
            || !continuation.replay_transfers().is_empty()
        {
            return Err(AiError::Conflict);
        }
        let mut expected_manifest = original.clone();
        expected_manifest.sources.push(crate::AiDataSourceRef {
            kind: "native_approved_outcome".to_owned(),
            reference: native_receipt_hash(&expected)?,
            classification: crate::DataClassification::Internal,
            trust: crate::AiSourceTrust::TrustedRuntime,
        });
        expected_manifest.estimated_bytes = u64::try_from(
            serde_json::to_vec(&ModelInputBlock::Json { value: expected })
                .map_err(|_| AiError::PersistenceFailed)?
                .len(),
        )
        .map_err(|_| AiError::Conflict)?;
        expected_manifest.estimated_tokens = expected_manifest.estimated_bytes;
        if continuation.transfers()[0] != expected_manifest {
            return Err(AiError::EgressDenied);
        }
        self.validate_native_egress(
            lease,
            &payload.source.scope,
            &expected_manifest,
            payload.outcome_egress_decision_id,
        )
        .await?;
        Ok((tool, continuation))
    }
}
