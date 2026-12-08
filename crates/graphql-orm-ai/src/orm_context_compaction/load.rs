use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::OrmPublicError;

use super::payloads::StoredCheckpointPayload;
use super::service::OrmAiContextCompactionService;
use super::types::AiLoadedContextCheckpoint;
use super::validation::{
    valid_hash, valid_provenance, validate_checkpoint_record, validate_session_binding,
};
use crate::orm_support::{content_context, map_context_compaction as map_orm, record_scope};
use crate::persistence::{AiContextCheckpointRecord, AiSessionRecord};
use crate::{AiContentProtectionPolicy, AiError, AiRunLease, AiScope};

impl OrmAiContextCompactionService {
    /// Loads and opens the latest valid protected checkpoint for one current
    /// run, returning a renewed fence.
    ///
    /// # Errors
    ///
    /// Fails closed for stale authority/fencing, malformed or over-bound
    /// checkpoint state, unready protection, or protected-content failure.
    pub async fn load_latest(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiLoadedContextCheckpoint>, AiError> {
        let lease = self.run_service.heartbeat(lease).await?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = record_scope(&session);
        validate_session_binding(&session, &lease, &scope)?;
        let (_principal, policy) = self.authorize(&lease, &scope).await?;
        let checkpoints = self.checkpoints(session.id).await?;
        if checkpoints.len() > self.limits.maximum_checkpoints_per_session {
            return Err(AiError::Conflict);
        }
        for checkpoint in &checkpoints {
            validate_checkpoint_record(checkpoint, session.id, session.message_head)?;
        }
        let Some(checkpoint) = checkpoints
            .iter()
            .find(|checkpoint| checkpoint.invalidated_at.is_none())
        else {
            return Ok(None);
        };
        let opened = self
            .open_checkpoint_chain(&policy, &scope, &checkpoints, checkpoint)
            .await?;
        Ok(Some(AiLoadedContextCheckpoint {
            checkpoint_id: checkpoint.id,
            through_sequence: checkpoint.through_sequence,
            source_hash: checkpoint.source_hash.clone(),
            token_estimate: checkpoint.token_estimate,
            provider_kind: checkpoint.provider_kind.clone(),
            provider_model: checkpoint.provider_model.clone(),
            summary: opened.summary,
            parent_checkpoint_id: opened.parent.map(|parent| parent.checkpoint_id),
            source_messages: opened.source_messages,
            lease,
        }))
    }

    async fn open_checkpoint(
        &self,
        policy: &AiContentProtectionPolicy,
        scope: &AiScope,
        checkpoint: &AiContextCheckpointRecord,
    ) -> Result<StoredCheckpointPayload, AiError> {
        let value = self
            .open_value(
                policy,
                content_context(
                    "graphql_orm_ai_context_checkpoints",
                    checkpoint.id,
                    "protected_summary",
                    scope,
                ),
                &checkpoint.protected_summary,
            )
            .await?;
        let payload: StoredCheckpointPayload =
            serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 1
            || payload.checkpoint_id != checkpoint.id
            || payload.session_id != checkpoint.session_id
            || payload.through_sequence != checkpoint.through_sequence
            || payload.source_hash != checkpoint.source_hash
            || payload.summary.trim().is_empty()
            || payload.summary.len() > self.limits.maximum_summary_bytes
            || payload.source_messages.is_empty()
            || payload.source_messages.len() > self.limits.maximum_source_messages
            || payload.lease_generation <= 0
            || payload.run_id.is_nil()
            || payload.attempt_id.is_nil()
            || payload.budget_reservation_id.is_nil()
            || payload.parent.as_ref().is_some_and(|parent| {
                parent.checkpoint_id.is_nil()
                    || parent.through_sequence <= 0
                    || parent.through_sequence >= checkpoint.through_sequence
                    || !valid_hash(&parent.source_hash)
            })
            || !valid_provenance(
                &payload.source_messages,
                payload.parent.as_ref(),
                payload.through_sequence,
            )
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(payload)
    }

    pub(super) async fn open_checkpoint_chain(
        &self,
        policy: &AiContentProtectionPolicy,
        scope: &AiScope,
        checkpoints: &[AiContextCheckpointRecord],
        latest: &AiContextCheckpointRecord,
    ) -> Result<StoredCheckpointPayload, AiError> {
        let mut by_id = HashMap::with_capacity(checkpoints.len());
        let mut valid_count = 0usize;
        for (index, checkpoint) in checkpoints.iter().enumerate() {
            if checkpoint.invalidated_at.is_none() {
                valid_count = valid_count
                    .checked_add(1)
                    .ok_or(AiError::PersistenceFailed)?;
                if by_id.insert(checkpoint.id, index).is_some() {
                    return Err(AiError::PersistenceFailed);
                }
            }
        }

        let mut visited = HashSet::with_capacity(valid_count);
        let mut current = latest;
        let mut latest_payload = None;
        loop {
            if current.invalidated_at.is_some() || !visited.insert(current.id) {
                return Err(AiError::PersistenceFailed);
            }
            let payload = self.open_checkpoint(policy, scope, current).await?;
            if latest_payload.is_none() {
                latest_payload = Some(payload.clone());
            }
            let Some(parent) = &payload.parent else {
                break;
            };
            let parent_index = *by_id
                .get(&parent.checkpoint_id)
                .ok_or(AiError::PersistenceFailed)?;
            let parent_record = &checkpoints[parent_index];
            if parent_record.through_sequence != parent.through_sequence
                || parent_record.source_hash != parent.source_hash
            {
                return Err(AiError::PersistenceFailed);
            }
            current = parent_record;
        }
        if visited.len() != valid_count {
            return Err(AiError::PersistenceFailed);
        }
        latest_payload.ok_or(AiError::PersistenceFailed)
    }
}
