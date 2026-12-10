//! Finalization, backoff, and terminal tombstone transitions for artifact cleanup.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::cleanup::cleanup_retry_facts;
use super::super::service::OrmAiAttachmentService;
use super::ArtifactCleanupOutcome;
use crate::AiError;
use crate::orm_support::map_transaction;
use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentArtifactRecordWhereInput, AiAuditEventRecord,
    CreateAiAuditEventRecordInput, UpdateAiAttachmentArtifactRecordInput,
};

impl OrmAiAttachmentService {
    pub(in super::super) async fn finish_artifact_cleanup(
        &self,
        claimed: &AiAttachmentArtifactRecord,
        external: ArtifactCleanupOutcome,
        now: i64,
    ) -> Result<bool, AiError> {
        let external_objects_absent = external == ArtifactCleanupOutcome::Absent;
        let terminal_unconfirmed = external == ArtifactCleanupOutcome::ProviderUnconfirmed
            && claimed.provider_delete_attempts.unwrap_or(0)
                >= i64::from(self.cleanup_limits.maximum_provider_delete_attempts);
        let id = claimed.id;
        let expected_version = claimed.row_version;
        let generation = claimed
            .cleanup_generation
            .ok_or(AiError::PersistenceFailed)?;
        let retry = if external_objects_absent {
            None
        } else {
            Some(cleanup_retry_facts(claimed.cleanup_retry_count, now)?)
        };
        let correlation_id = format!("attachment-artifact-cleanup:{id}:{generation}");
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let (update, outcome, reason_code) = if external_objects_absent {
                        (
                            UpdateAiAttachmentArtifactRecordInput {
                                blob_reference: Some(None),
                                protected_content: Some(None),
                                provider_kind: Some(None),
                                provider_profile_id: Some(None),
                                provider_reference: Some(None),
                                provider_expires_at: Some(None),
                                cleanup_state: Some(Some(
                                    AttachmentArtifactCleanupState::Complete.as_str().to_owned(),
                                )),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_next_attempt_at: Some(None),
                                deleted_at: Some(Some(now)),
                                ..Default::default()
                            },
                            "succeeded",
                            "artifact_objects_deleted",
                        )
                    } else if terminal_unconfirmed {
                        (
                            UpdateAiAttachmentArtifactRecordInput {
                                blob_reference: Some(None),
                                detected_mime: Some(None),
                                sha256: Some(None),
                                byte_count: Some(0),
                                protected_content: Some(None),
                                provider_expires_at: Some(None),
                                cleanup_state: Some(Some(
                                    AttachmentArtifactCleanupState::CleanupUnconfirmed
                                        .as_str()
                                        .to_owned(),
                                )),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_next_attempt_at: Some(None),
                                deleted_at: Some(Some(now)),
                                // Retain provider identifiers for operator reconciliation;
                                // the local tombstone never proves provider absence.
                                ..Default::default()
                            },
                            "unconfirmed",
                            "provider_cleanup_attempts_exhausted",
                        )
                    } else {
                        let (next_retry_count, next_attempt_at) =
                            retry.expect("failed artifact deletion has retry facts");
                        (
                            UpdateAiAttachmentArtifactRecordInput {
                                cleanup_state: Some(Some(
                                    AttachmentArtifactCleanupState::CleanupBackoff
                                        .as_str()
                                        .to_owned(),
                                )),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_retry_count: Some(Some(next_retry_count)),
                                cleanup_next_attempt_at: Some(Some(next_attempt_at)),
                                ..Default::default()
                            },
                            "failed",
                            "artifact_cleanup_unconfirmed",
                        )
                    };
                    let result = tx
                        .compare_and_swap::<AiAttachmentArtifactRecord>(
                            &id,
                            expected_version,
                            AiAttachmentArtifactRecordWhereInput::default(),
                            update,
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(result, ConditionalUpdateOutcome::Updated(_)) {
                        return Ok(false);
                    }
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "attachment-cleanup".to_owned(),
                        action: "cleanup_attachment_artifact_objects".to_owned(),
                        resource_kind: "ai_attachment_artifact".to_owned(),
                        resource_reference: id.to_string(),
                        outcome: outcome.to_owned(),
                        reason_code: reason_code.to_owned(),
                        correlation_id,
                        causation_id: Some(id.to_string()),
                        policy_version: Some("attachment-artifact-cleanup-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(true)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
