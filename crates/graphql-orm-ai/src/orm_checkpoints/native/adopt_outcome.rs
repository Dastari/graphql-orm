//! Native approved outcome checkpoint adoption.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::types::{NativeApprovedOutcome, OUTCOME_KIND};
use crate::orm_checkpoints::payloads::ProviderResultSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::validate_session_binding;
use crate::orm_checkpoints::types::AiAdoptedSupervisedToolBatch;
use crate::orm_native_approvals::native_receipt_hash;
use crate::orm_support::map_orm;
use crate::persistence::{AiSessionRecord, AiToolCallRecord};
use crate::{AiError, AiRunLease, AiScope, ModelInputBlock};

impl OrmAiCoordinatorCheckpointService {
    pub(in crate::orm_checkpoints) async fn adopt_native_outcome(
        &self,
        lease: &AiRunLease,
        id: Uuid,
    ) -> Result<AiAdoptedSupervisedToolBatch, AiError> {
        if lease.state() != crate::AiRunState::Running || lease.latest_checkpoint_id() != Some(id) {
            return Err(AiError::Conflict);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let (row, value) = self
            .open_native_checkpoint(lease, id, OUTCOME_KIND, &scope, &policy)
            .await?;
        let payload: NativeApprovedOutcome =
            serde_json::from_value(value).map_err(|_| AiError::Conflict)?;
        let provider: ProviderResultSnapshot =
            serde_json::from_value(payload.source.provider_result.clone())
                .map_err(|_| AiError::Conflict)?;
        if payload.source.scope != scope
            || provider.lease_generation > row.lease_generation
            || provider.budget_reservation_id
                != row.budget_reservation_id.ok_or(AiError::Conflict)?
            || provider.provider_response_id != row.provider_response_id
        {
            return Err(AiError::Conflict);
        }
        let (tool, mut continuation) = self
            .validate_native_outcome(lease, &payload, &policy)
            .await?;
        let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        if call.lease_generation != row.lease_generation {
            return Err(AiError::Conflict);
        }
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        if current.reference() != principal.reference() || current_policy != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        self.reauthorize_native_rules(lease, &payload.source)
            .await?;
        let [ModelInputBlock::Json { value }] = continuation.input() else {
            return Err(AiError::Conflict);
        };
        continuation.native_reset_evidence = Some(std::sync::Arc::new(
            crate::provider_session::AiVerifiedNativeContinuation {
                session_id: lease.session_id(),
                run_id: lease.run_id(),
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                checkpoint_id: row.id,
                checkpoint_hash: row.checkpoint_hash,
                tool_call_id: call.id,
                tool_row_version: call.row_version,
                approval_id: payload.approval_id,
                outcome_hash: native_receipt_hash(value)?,
            },
        ));
        Ok(AiAdoptedSupervisedToolBatch {
            checkpoint_id: id,
            approval_id: crate::AiApprovalId(payload.approval_id),
            tool_call_id: crate::AiToolCallId(tool.id),
            provider_turns: payload.source.provider_turns,
            total_tool_calls: payload.source.total_tool_calls,
            scope,
            continuation,
            rule_fingerprint: payload.source.rule_fingerprint,
            rule_usage: payload.source.rule_usage,
            native: true,
        })
    }
}
