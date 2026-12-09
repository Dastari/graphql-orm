//! Native approved outcome checkpoint persistence.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::support::native_context;
use super::types::{NativeApprovedOutcome, OUTCOME_KIND, SOURCE_KIND};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::enforce_size;
use crate::orm_checkpoints::types::{
    AiAdoptedSupervisedProviderTurn, AiProtectedSupervisedToolBatch,
};
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::orm_support::map_orm;
use crate::persistence::{AiApprovalRecord, AiToolCallRecord};
use crate::{AiAgentContinuation, AiError, AiPersistedApplicationToolCall};

impl OrmAiCoordinatorCheckpointService {
    pub(crate) async fn persist_native_approved_outcome(
        &self,
        adopted: AiAdoptedSupervisedProviderTurn,
        completed: &AiPersistedApplicationToolCall,
        continuation: AiAgentContinuation,
        outcome_egress_decision_id: Uuid,
    ) -> Result<AiProtectedSupervisedToolBatch, AiError> {
        let lease = completed.lease();
        if lease.state() != crate::AiRunState::Running
            || lease.latest_checkpoint_id() != Some(adopted.checkpoint_id)
            || completed.id() != adopted.tool_call_id
        {
            return Err(AiError::Conflict);
        }
        let source = adopted.native.ok_or(AiError::Conflict)?;
        let (_, policy) = self.current_policy(lease, &source.scope).await?;
        let (source_row, source_value) = self
            .open_native_checkpoint(
                lease,
                adopted
                    .native_source_checkpoint_id
                    .ok_or(AiError::Conflict)?,
                SOURCE_KIND,
                &source.scope,
                &policy,
            )
            .await?;
        if source_value
            != serde_json::to_value(source.as_ref()).map_err(|_| AiError::PersistenceFailed)?
        {
            return Err(AiError::Conflict);
        }
        let proof = self
            .validate_native_source(
                lease,
                &source,
                &policy,
                "finalized",
                Some(source_row.id),
                true,
            )
            .await?;
        let approval_id = proof.candidate.final_approval_id.ok_or(AiError::Conflict)?;
        let approval =
            AiApprovalRecord::find_by_id(self.run_service.custody_database(), &approval_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let payload = NativeApprovedOutcome {
            format_version: 1,
            checkpoint_kind: OUTCOME_KIND.to_owned(),
            source_checkpoint_id: source_row.id,
            source_checkpoint_hash: source_row.checkpoint_hash,
            source: *source,
            completed_tool: completed.checkpoint_value().ok_or(AiError::EgressDenied)?,
            continuation: continuation.checkpoint_value(),
            outcome_egress_decision_id,
            approval_id,
            approval_binding_hash: approval.binding_hash,
            approval_preview_hash: approval.action_preview_hash,
            approval_policy_version: approval.policy_version,
            approval_authorization_state_digest: approval.authorization_state_digest,
        };
        let (tool, _) = self
            .validate_native_outcome(lease, &payload, &policy)
            .await?;
        let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        if call.lease_generation != lease.lease_generation() {
            return Err(AiError::Conflict);
        }
        let id = Uuid::new_v4();
        let value = serde_json::to_value(&payload).map_err(|_| AiError::PersistenceFailed)?;
        enforce_size(&value, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(&policy, native_context(id, &payload.source.scope), value)
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;
        let (_, current_policy) = self.current_policy(lease, &payload.source.scope).await?;
        if current_policy != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        self.reauthorize_native_rules(lease, &payload.source)
            .await?;
        let requested_tool_id = proof.provider.tool_calls[payload.source.pending_call_index]
            .tool_id
            .clone();
        let provider = proof.provider;
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            id,
            OUTCOME_KIND,
            provider.provider_kind.as_str(),
            &provider.provider_model,
            provider.provider_response_id.as_deref(),
            provider.budget_reservation_id,
            &protected_state,
        )?;
        let renewed = self
            .run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: Some(
                        crate::orm_runs::PreparedNativeCheckpointBinding::Outcome {
                            candidate_id: payload.source.candidate_id,
                            source_checkpoint_id: payload.source_checkpoint_id,
                            pending_call_index: payload.source.pending_call_index,
                            callback_count: payload.source.outcomes.len(),
                        },
                    ),
                    id,
                    checkpoint_kind: OUTCOME_KIND.to_owned(),
                    provider_kind: provider.provider_kind.as_str().to_owned(),
                    provider_model: provider.provider_model,
                    provider_response_id: provider.provider_response_id,
                    retained_response_profile: None,
                    budget_reservation_id: provider.budget_reservation_id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: vec![PreparedCoordinatorCheckpointTool {
                        id: tool.id,
                        provider_call_id: tool.provider_call_id,
                        tool_id: requested_tool_id,
                        result_egress_manifest_hash: tool.egress_manifest.stable_hash(),
                    }],
                },
            )
            .await?;
        Ok(AiProtectedSupervisedToolBatch {
            checkpoint_id: id,
            tool_call_id: completed.id(),
            lease: renewed,
            provider_turns: payload.source.provider_turns,
            total_tool_calls: payload.source.total_tool_calls,
            scope: payload.source.scope,
            rule_fingerprint: payload.source.rule_fingerprint,
            rule_usage: payload.source.rule_usage,
        })
    }
}
