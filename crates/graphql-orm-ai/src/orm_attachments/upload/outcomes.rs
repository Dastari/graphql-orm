use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiAttachmentService;
use super::super::support::safe_reason;
use crate::AiError;
use crate::orm_support::map_transaction;
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, UpdateAiAttachmentRecordInput,
};

pub(super) struct RejectedUploadFacts {
    pub(super) detected_mime: Option<String>,
    pub(super) byte_count: Option<i64>,
    pub(super) sha256: Option<String>,
    pub(super) scanner_version: Option<String>,
    pub(super) policy_version: Option<String>,
    pub(super) reason_code: String,
}

impl OrmAiAttachmentService {
    pub(super) async fn finish_external_phase(
        &self,
        claimed: &AiAttachmentRecord,
        update: UpdateAiAttachmentRecordInput,
    ) -> Result<AiAttachmentRecord, AiError> {
        let id = claimed.id;
        let expected_version = claimed.row_version;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let outcome = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &id,
                            expected_version,
                            AiAttachmentRecordWhereInput::default(),
                            update,
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(record) => Ok(record),
                        ConditionalUpdateOutcome::NotFound => Err(OrmPublicError::not_found()),
                        ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn reject_upload(
        &self,
        claimed: &AiAttachmentRecord,
        facts: RejectedUploadFacts,
    ) -> Result<(), AiError> {
        let blob_reference = claimed
            .quarantine_blob_reference
            .as_deref()
            .ok_or(AiError::PersistenceFailed)?;
        let deleted = self.blob_store.delete_blob(blob_reference).await.is_ok();
        self.finish_external_phase(
            claimed,
            UpdateAiAttachmentRecordInput {
                quarantine_blob_reference: deleted.then_some(None),
                detected_mime: Some(facts.detected_mime),
                byte_count: Some(facts.byte_count),
                sha256: Some(facts.sha256),
                quarantine_state: Some(AttachmentQuarantineState::Rejected.as_str().to_owned()),
                scan_state: Some(AttachmentScanState::Rejected.as_str().to_owned()),
                processing_state: Some(
                    if deleted {
                        AttachmentProcessingState::Complete
                    } else {
                        AttachmentProcessingState::CleanupRequired
                    }
                    .as_str()
                    .to_owned(),
                ),
                processing_expires_at: Some(None),
                scanner_version: Some(facts.scanner_version),
                acceptance_policy_version: Some(facts.policy_version),
                rejection_code: Some(Some(safe_reason(&facts.reason_code))),
                ..Default::default()
            },
        )
        .await?;
        Ok(())
    }

    pub(super) async fn fail_upload(
        &self,
        claimed: &AiAttachmentRecord,
        cleanup_blob: bool,
        reason_code: &str,
    ) -> Result<(), AiError> {
        let quarantine_deleted = if cleanup_blob {
            match claimed.quarantine_blob_reference.as_deref() {
                Some(reference) => self.blob_store.delete_blob(reference).await.is_ok(),
                None => true,
            }
        } else {
            false
        };
        self.finish_external_phase(
            claimed,
            UpdateAiAttachmentRecordInput {
                quarantine_blob_reference: quarantine_deleted.then_some(None),
                quarantine_state: Some(AttachmentQuarantineState::Failed.as_str().to_owned()),
                scan_state: Some(AttachmentScanState::Failed.as_str().to_owned()),
                processing_state: Some(
                    if quarantine_deleted {
                        AttachmentProcessingState::Complete
                    } else {
                        AttachmentProcessingState::CleanupRequired
                    }
                    .as_str()
                    .to_owned(),
                ),
                processing_expires_at: Some(None),
                rejection_code: Some(Some(safe_reason(reason_code))),
                ..Default::default()
            },
        )
        .await?;
        Ok(())
    }
}
