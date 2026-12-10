use std::sync::atomic::Ordering;

use graphql_orm_storage::{BlobPutOptions, BlobWriteOutcome, StorageByteStream};
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use super::super::support::scope_hash;
use super::body::bounded_upload_body;
use super::outcomes::RejectedUploadFacts;
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{AiAttachmentRecord, UpdateAiAttachmentRecordInput};
use crate::sha256::valid_sha256;
use crate::{AiError, AiScope};

pub(super) struct AcceptedUpload {
    pub(super) detected_mime: String,
    pub(super) byte_count: i64,
    pub(super) sha256_hex: String,
    pub(super) scanner_version: String,
    pub(super) policy_version: String,
}

impl OrmAiAttachmentService {
    pub(super) async fn store_quarantine_blob(
        &self,
        claimed: &AiAttachmentRecord,
        quarantine_key: &str,
        expected_bytes: u64,
        body: StorageByteStream,
    ) -> Result<(BlobWriteOutcome, i64), AiError> {
        let (body, exceeded) = bounded_upload_body(
            body,
            expected_bytes.min(self.limits.maximum_attachment_bytes),
            quarantine_key,
        );
        let outcome = match self
            .blob_store
            .put_blob_if_not_exists(
                quarantine_key,
                body,
                BlobPutOptions {
                    content_type: claimed.declared_mime.clone(),
                },
            )
            .await
        {
            Ok(Some(outcome)) if !exceeded.load(Ordering::SeqCst) => outcome,
            // Checked before the key-conflict arm: a store may report the
            // size-limit body error as `Ok(None)`.
            _ if exceeded.load(Ordering::SeqCst) => {
                // `reject_upload` deletes whatever partial object the store
                // kept under the quarantine key.
                self.reject_upload(
                    claimed,
                    RejectedUploadFacts {
                        detected_mime: None,
                        byte_count: None,
                        sha256: None,
                        scanner_version: None,
                        policy_version: None,
                        reason_code: "upload_size_exceeded".to_owned(),
                    },
                )
                .await?;
                return Err(AiError::InvalidInput(
                    "attachment byte count does not match ticket".to_owned(),
                ));
            }
            Ok(None) => {
                self.fail_upload(claimed, false, "quarantine_key_conflict")
                    .await?;
                return Err(AiError::Conflict);
            }
            Ok(Some(_)) | Err(_) => {
                self.fail_upload(claimed, true, "quarantine_write_failed")
                    .await?;
                return Err(AiError::PersistenceFailed);
            }
        };
        let byte_count =
            i64::try_from(outcome.size_bytes).map_err(|_| AiError::PersistenceFailed)?;
        if outcome.size_bytes != expected_bytes
            || outcome.size_bytes > self.limits.maximum_attachment_bytes
            || !valid_sha256(&outcome.sha256_hex)
        {
            self.reject_upload(
                claimed,
                RejectedUploadFacts {
                    detected_mime: None,
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: None,
                    policy_version: None,
                    reason_code: "stored_size_or_hash_mismatch".to_owned(),
                },
            )
            .await?;
            return Err(AiError::InvalidInput(
                "attachment storage result does not match ticket".to_owned(),
            ));
        }
        Ok((outcome, byte_count))
    }

    pub(super) async fn promote_quarantine_blob(
        &self,
        claimed: &AiAttachmentRecord,
        scope: &AiScope,
        attachment_id: Uuid,
        quarantine_key: &str,
        accepted: AcceptedUpload,
    ) -> Result<AiAttachmentRecord, AiError> {
        let final_key = format!(
            "ai-attachments/objects/{}/{attachment_id}/{}",
            scope_hash(scope),
            Uuid::new_v4()
        );
        if self
            .blob_store
            .copy_blob(quarantine_key, &final_key)
            .await
            .is_err()
        {
            self.fail_upload(claimed, true, "quarantine_promotion_failed")
                .await?;
            return Err(AiError::PersistenceFailed);
        }
        if self.blob_store.delete_blob(quarantine_key).await.is_err() {
            let final_deleted = self.blob_store.delete_blob(&final_key).await.is_ok();
            self.finish_external_phase(
                claimed,
                UpdateAiAttachmentRecordInput {
                    blob_reference: (!final_deleted).then_some(Some(final_key)),
                    quarantine_blob_reference: Some(Some(quarantine_key.to_owned())),
                    quarantine_state: Some(AttachmentQuarantineState::Failed.as_str().to_owned()),
                    scan_state: Some(AttachmentScanState::Failed.as_str().to_owned()),
                    processing_state: Some(
                        AttachmentProcessingState::CleanupRequired
                            .as_str()
                            .to_owned(),
                    ),
                    processing_expires_at: Some(None),
                    rejection_code: Some(Some("quarantine_cleanup_failed".to_owned())),
                    ..Default::default()
                },
            )
            .await?;
            return Err(AiError::PersistenceFailed);
        }
        match self
            .finish_external_phase(
                claimed,
                UpdateAiAttachmentRecordInput {
                    blob_reference: Some(Some(final_key.clone())),
                    quarantine_blob_reference: Some(None),
                    detected_mime: Some(Some(accepted.detected_mime)),
                    byte_count: Some(Some(accepted.byte_count)),
                    sha256: Some(Some(accepted.sha256_hex)),
                    quarantine_state: Some(AttachmentQuarantineState::Ready.as_str().to_owned()),
                    scan_state: Some(AttachmentScanState::Clean.as_str().to_owned()),
                    processing_state: Some(AttachmentProcessingState::Ready.as_str().to_owned()),
                    processing_expires_at: Some(None),
                    scanner_version: Some(Some(accepted.scanner_version)),
                    acceptance_policy_version: Some(Some(accepted.policy_version)),
                    rejection_code: Some(None),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(updated) => Ok(updated),
            Err(error) => {
                let _ = self.blob_store.delete_blob(&final_key).await;
                Err(error)
            }
        }
    }
}
