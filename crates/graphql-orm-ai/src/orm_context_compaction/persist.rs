use super::payloads::{StoredCheckpointPayload, StoredParent};
use super::service::OrmAiContextCompactionService;
use super::types::{AiPersistedContextCheckpoint, AiPreparedContextCompaction};
use super::validation::{summary_text, validate_result};
use crate::orm_runs::PreparedContextCheckpoint;
use crate::orm_support::content_context;
use crate::{AiError, AiProviderCallResult};

impl OrmAiContextCompactionService {
    /// Persists a provider result produced from one exact prepared compaction.
    ///
    /// # Errors
    ///
    /// Fails closed unless the result matches the current run fence, exact
    /// request, provider/model, and exact source manifest; has committed,
    /// positive usage; contains only bounded visible summary text; and every
    /// parent/message/block still exactly matches inside the final fenced
    /// transaction.
    pub async fn persist(
        &self,
        prepared: AiPreparedContextCompaction,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedContextCheckpoint, AiError> {
        validate_result(&prepared, result)?;
        let summary = summary_text(result.events(), prepared.limits.maximum_summary_bytes)?;
        let token_estimate =
            i64::try_from(result.usage().output_tokens).map_err(|_| AiError::Conflict)?;
        if token_estimate <= 0 {
            return Err(AiError::Conflict);
        }
        let (_principal, policy) = self.authorize(&prepared.lease, &prepared.scope).await?;
        let payload = StoredCheckpointPayload {
            format_version: 1,
            checkpoint_id: prepared.checkpoint_id,
            session_id: prepared.lease.session_id().0,
            through_sequence: prepared.through_sequence,
            source_hash: prepared.source_hash.clone(),
            summary,
            parent: prepared.parent.as_ref().map(|parent| StoredParent {
                checkpoint_id: parent.id,
                through_sequence: parent.through_sequence,
                source_hash: parent.source_hash.clone(),
            }),
            source_messages: prepared.provenance.clone(),
            run_id: prepared.lease.run_id().0,
            attempt_id: prepared.lease.attempt_id(),
            lease_generation: prepared.lease.lease_generation(),
            budget_reservation_id: result.budget_reservation_id().0,
        };
        let protected_summary = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_context_checkpoints",
                    prepared.checkpoint_id,
                    "protected_summary",
                    &prepared.scope,
                ),
                serde_json::to_value(payload).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let checkpoint_id = prepared.checkpoint_id;
        let through_sequence = prepared.through_sequence;
        let source_hash = prepared.source_hash.clone();
        let lease = self
            .run_service
            .append_context_checkpoint(
                &prepared.lease,
                PreparedContextCheckpoint {
                    id: checkpoint_id,
                    through_sequence,
                    source_hash: source_hash.clone(),
                    token_estimate,
                    selection: prepared.selection,
                    protected_summary,
                    expected_parent: prepared.parent,
                    sources: prepared.sources,
                    maximum_checkpoints_per_session: prepared
                        .limits
                        .maximum_checkpoints_per_session,
                    expected_owner_principal_kind: prepared.expected_owner_principal_kind,
                    expected_owner_subject: prepared.expected_owner_subject,
                    expected_scope_kind: prepared.scope.kind,
                    expected_scope_id: prepared.scope.id,
                    expected_tenant_id: prepared.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedContextCheckpoint {
            checkpoint_id,
            through_sequence,
            source_hash,
            token_estimate,
            lease,
        })
    }
}
