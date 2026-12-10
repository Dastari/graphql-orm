use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiAttachmentService;
use crate::AiError;
use crate::orm_support::map_transaction;
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiAuditEventRecord,
    CreateAiAuditEventRecordInput, UpdateAiAttachmentRecordInput,
};

impl OrmAiAttachmentService {
    pub(super) async fn finish_cleanup(
        &self,
        claimed: &AiAttachmentRecord,
        storage_deleted: bool,
        now: i64,
    ) -> Result<bool, AiError> {
        let id = claimed.id;
        let expected_version = claimed.row_version;
        let generation = claimed
            .cleanup_generation
            .ok_or(AiError::PersistenceFailed)?;
        let retry = if storage_deleted {
            None
        } else {
            let next_retry_count = claimed
                .cleanup_retry_count
                .unwrap_or(0)
                .checked_add(1)
                .ok_or(AiError::PersistenceFailed)?;
            let retry_shift = u32::try_from(next_retry_count.min(6)).unwrap_or(6);
            let retry_delay_seconds = 60_i64.checked_shl(retry_shift).unwrap_or(3_600).min(3_600);
            let next_attempt_at = now
                .checked_add(retry_delay_seconds)
                .ok_or(AiError::PersistenceFailed)?;
            Some((next_retry_count, next_attempt_at))
        };
        let correlation_id = format!("attachment-cleanup:{id}:{generation}");
        let original_state = claimed.quarantine_state.clone();
        let existing_reason = claimed.rejection_code.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let (update, outcome, reason_code) = if storage_deleted {
                        let mut update = UpdateAiAttachmentRecordInput {
                            blob_reference: Some(None),
                            quarantine_blob_reference: Some(None),
                            upload_token_hash: Some(None),
                            processing_state: Some(
                                AttachmentProcessingState::Complete.as_str().to_owned(),
                            ),
                            processing_expires_at: Some(None),
                            cleanup_lease_expires_at: Some(None),
                            cleanup_next_attempt_at: Some(None),
                            ..Default::default()
                        };
                        let reason_code =
                            match AttachmentQuarantineState::from_persisted(&original_state) {
                                Some(AttachmentQuarantineState::PendingUpload) => {
                                    update.quarantine_state = Some(
                                        AttachmentQuarantineState::Expired.as_str().to_owned(),
                                    );
                                    update.scan_state =
                                        Some(AttachmentScanState::Failed.as_str().to_owned());
                                    update.rejection_code =
                                        Some(Some("upload_ticket_expired".to_owned()));
                                    update.deleted_at = Some(Some(now));
                                    "upload_ticket_expired"
                                }
                                Some(AttachmentQuarantineState::Uploading) => {
                                    update.quarantine_state =
                                        Some(AttachmentQuarantineState::Failed.as_str().to_owned());
                                    update.scan_state =
                                        Some(AttachmentScanState::Failed.as_str().to_owned());
                                    update.rejection_code =
                                        Some(Some("upload_processing_expired".to_owned()));
                                    "upload_processing_expired"
                                }
                                Some(AttachmentQuarantineState::Deleting) => {
                                    update.quarantine_state = Some(
                                        AttachmentQuarantineState::Deleted.as_str().to_owned(),
                                    );
                                    update.deleted_at = Some(Some(now));
                                    "attachment_deleted"
                                }
                                _ => "orphan_objects_deleted",
                            };
                        (update, "succeeded", reason_code.to_owned())
                    } else {
                        let (next_retry_count, next_attempt_at) =
                            retry.expect("failed deletion has retry facts");
                        (
                            UpdateAiAttachmentRecordInput {
                                processing_state: Some(
                                    AttachmentProcessingState::CleanupBackoff
                                        .as_str()
                                        .to_owned(),
                                ),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_retry_count: Some(Some(next_retry_count)),
                                cleanup_next_attempt_at: Some(Some(next_attempt_at)),
                                rejection_code: Some(Some(
                                    existing_reason
                                        .unwrap_or_else(|| "storage_cleanup_failed".to_owned()),
                                )),
                                ..Default::default()
                            },
                            "failed",
                            "storage_cleanup_unconfirmed".to_owned(),
                        )
                    };
                    let result = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &id,
                            expected_version,
                            AiAttachmentRecordWhereInput::default(),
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
                        action: "cleanup_attachment_objects".to_owned(),
                        resource_kind: "ai_attachment".to_owned(),
                        resource_reference: id.to_string(),
                        outcome: outcome.to_owned(),
                        reason_code,
                        correlation_id,
                        causation_id: Some(id.to_string()),
                        policy_version: Some("attachment-cleanup-v1".to_owned()),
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
