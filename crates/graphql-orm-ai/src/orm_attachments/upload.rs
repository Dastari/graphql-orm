use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use futures::StreamExt;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm_storage::{BlobPutOptions, StorageByteStream, StorageError};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use super::service::OrmAiAttachmentService;
use super::support::{
    attachment_view, constant_time_hash_eq, safe_reason, scope_hash, session_scope, token_hash,
};
use crate::orm_support::{map_orm, map_transaction, principal_identity};
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, UpdateAiAttachmentRecordInput,
};
use crate::sha256::valid_sha256;
use crate::{
    AiAttachmentCandidate, AiAttachmentScanRequest, AiAttachmentScanVerdict,
    AiAttachmentUploadService, AiAttachmentView, AiError, AiScope, AiSessionAction, AiSessionId,
    valid_safe_reference,
};

struct RejectedUploadFacts {
    detected_mime: Option<String>,
    byte_count: Option<i64>,
    sha256: Option<String>,
    scanner_version: Option<String>,
    policy_version: Option<String>,
    reason_code: String,
}

impl OrmAiAttachmentService {
    async fn claim_upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
        token: &SecretString,
    ) -> Result<(AiAttachmentRecord, AiScope), AiError> {
        let attachment = AiAttachmentRecord::find_by_id(&self.database, &attachment_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(attachment.session_id),
                AiSessionAction::Write,
            )
            .await?;
        let scope = session_scope(&session);
        let (kind, subject) = principal_identity(principal);
        let subject = subject.to_owned();
        let token_hash = token_hash(token.expose_secret());
        let now = self.clock.now().unix_timestamp();
        let processing_expires_at = now
            .checked_add(self.limits.upload_processing_ttl.whole_seconds())
            .ok_or_else(|| {
                AiError::InvalidConfiguration("attachment processing expiry overflow".to_owned())
            })?;
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiAttachmentRecord>(&attachment_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let current_hash = current
                        .upload_token_hash
                        .as_deref()
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if current.owner_principal_kind != kind
                        || current.owner_subject != subject
                        || current.session_id != session.id
                        || current.quarantine_state
                            != AttachmentQuarantineState::PendingUpload.as_str()
                        || current.deleted_at.is_some()
                        || current
                            .upload_expires_at
                            .is_none_or(|expires_at| expires_at <= now)
                        || !constant_time_hash_eq(current_hash, &token_hash)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &attachment_id,
                            current.row_version,
                            AiAttachmentRecordWhereInput::default(),
                            UpdateAiAttachmentRecordInput {
                                upload_token_hash: Some(None),
                                quarantine_state: Some(
                                    AttachmentQuarantineState::Uploading.as_str().to_owned(),
                                ),
                                processing_state: Some(
                                    AttachmentProcessingState::Scanning.as_str().to_owned(),
                                ),
                                processing_expires_at: Some(Some(processing_expires_at)),
                                ..Default::default()
                            },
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
            .map_err(map_transaction)?;
        Ok((updated, scope))
    }

    async fn finish_external_phase(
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

    async fn reject_upload(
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

    async fn fail_upload(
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

#[async_trait]
impl AiAttachmentUploadService for OrmAiAttachmentService {
    async fn upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
        token: SecretString,
        body: StorageByteStream,
    ) -> Result<AiAttachmentView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if body
            .size_hint()
            .is_some_and(|size| size == 0 || size > self.limits.maximum_attachment_bytes)
        {
            return Err(AiError::InvalidInput(
                "attachment exceeds configured byte limit".to_owned(),
            ));
        }
        let (claimed, scope) = self.claim_upload(principal, attachment_id, &token).await?;
        let expected_bytes = u64::try_from(
            claimed
                .expected_byte_count
                .ok_or(AiError::PersistenceFailed)?,
        )
        .map_err(|_| AiError::PersistenceFailed)?;
        if body.size_hint().is_some_and(|size| size != expected_bytes) {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: None,
                    byte_count: None,
                    sha256: None,
                    scanner_version: None,
                    policy_version: None,
                    reason_code: "declared_size_mismatch".to_owned(),
                },
            )
            .await?;
            return Err(AiError::InvalidInput(
                "attachment byte count does not match ticket".to_owned(),
            ));
        }
        let quarantine_key = claimed
            .quarantine_blob_reference
            .as_deref()
            .ok_or(AiError::PersistenceFailed)?;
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
                    &claimed,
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
                self.fail_upload(&claimed, false, "quarantine_key_conflict")
                    .await?;
                return Err(AiError::Conflict);
            }
            Ok(Some(_)) | Err(_) => {
                self.fail_upload(&claimed, true, "quarantine_write_failed")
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
                &claimed,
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
        let blob = match self.blob_store.get_blob(quarantine_key).await {
            Ok(blob) => blob,
            Err(_) => {
                self.fail_upload(&claimed, true, "quarantine_read_failed")
                    .await?;
                return Err(AiError::PersistenceFailed);
            }
        };
        let scan_request = AiAttachmentScanRequest {
            attachment_id,
            safe_filename: claimed.safe_filename.clone(),
            declared_mime: claimed.declared_mime.clone(),
            byte_count: outcome.size_bytes,
            sha256: outcome.sha256_hex.clone(),
        };
        let report = match self.scanner.scan(&scan_request, blob.body).await {
            Ok(report) => report,
            Err(_) => {
                self.fail_upload(&claimed, true, "scan_unavailable").await?;
                return Err(AiError::PersistenceFailed);
            }
        };
        if report.observed_byte_count() != outcome.size_bytes
            || report.observed_sha256() != outcome.sha256_hex
        {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: Some(report.detected_mime().to_owned()),
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: Some(report.scanner_version().to_owned()),
                    policy_version: None,
                    reason_code: "scan_attestation_mismatch".to_owned(),
                },
            )
            .await?;
            return Err(AiError::PersistenceFailed);
        }
        if let AiAttachmentScanVerdict::Reject { reason_code } = report.verdict() {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: Some(report.detected_mime().to_owned()),
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: Some(report.scanner_version().to_owned()),
                    policy_version: None,
                    reason_code: reason_code.to_owned(),
                },
            )
            .await?;
            return Err(AiError::Forbidden);
        }
        let candidate = AiAttachmentCandidate {
            attachment_id,
            safe_filename: claimed.safe_filename.clone(),
            detected_mime: report.detected_mime().to_owned(),
            byte_count: outcome.size_bytes,
            sha256: outcome.sha256_hex.clone(),
            scanner_version: report.scanner_version().to_owned(),
        };
        let decision = self
            .acceptance_policy
            .authorize(principal, &scope, &candidate)
            .await;
        if !valid_safe_reference(&decision.policy_version, 128)
            || !valid_safe_reference(&decision.reason_code, 128)
        {
            self.fail_upload(&claimed, true, "acceptance_policy_invalid")
                .await?;
            return Err(AiError::PersistenceFailed);
        }
        if !decision.is_allowed() {
            self.reject_upload(
                &claimed,
                RejectedUploadFacts {
                    detected_mime: Some(candidate.detected_mime),
                    byte_count: Some(byte_count),
                    sha256: Some(outcome.sha256_hex),
                    scanner_version: Some(candidate.scanner_version),
                    policy_version: Some(decision.policy_version),
                    reason_code: decision.reason_code,
                },
            )
            .await?;
            return Err(AiError::Forbidden);
        }
        let final_key = format!(
            "ai-attachments/objects/{}/{attachment_id}/{}",
            scope_hash(&scope),
            Uuid::new_v4()
        );
        if self
            .blob_store
            .copy_blob(quarantine_key, &final_key)
            .await
            .is_err()
        {
            self.fail_upload(&claimed, true, "quarantine_promotion_failed")
                .await?;
            return Err(AiError::PersistenceFailed);
        }
        if self.blob_store.delete_blob(quarantine_key).await.is_err() {
            let final_deleted = self.blob_store.delete_blob(&final_key).await.is_ok();
            self.finish_external_phase(
                &claimed,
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
        let updated = match self
            .finish_external_phase(
                &claimed,
                UpdateAiAttachmentRecordInput {
                    blob_reference: Some(Some(final_key.clone())),
                    quarantine_blob_reference: Some(None),
                    detected_mime: Some(Some(report.detected_mime().to_owned())),
                    byte_count: Some(Some(byte_count)),
                    sha256: Some(Some(outcome.sha256_hex)),
                    quarantine_state: Some(AttachmentQuarantineState::Ready.as_str().to_owned()),
                    scan_state: Some(AttachmentScanState::Clean.as_str().to_owned()),
                    processing_state: Some(AttachmentProcessingState::Ready.as_str().to_owned()),
                    processing_expires_at: Some(None),
                    scanner_version: Some(Some(report.scanner_version().to_owned())),
                    acceptance_policy_version: Some(Some(decision.policy_version)),
                    rejection_code: Some(None),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(updated) => updated,
            Err(error) => {
                let _ = self.blob_store.delete_blob(&final_key).await;
                return Err(error);
            }
        };
        Ok(attachment_view(&updated))
    }
}

/// Counts upload bytes as storage pulls them and ends the body with an error,
/// instead of the chunk that would pass `limit`, so storage never receives
/// more than `limit` bytes. The returned flag records that the limit was hit,
/// whatever error or outcome the store then reports.
fn bounded_upload_body(
    body: StorageByteStream,
    limit: u64,
    key: &str,
) -> (StorageByteStream, Arc<AtomicBool>) {
    let exceeded = Arc::new(AtomicBool::new(false));
    let flag = exceeded.clone();
    let key = key.to_owned();
    let size_hint = body.size_hint();
    let bounded = futures::stream::unfold(
        (body.into_inner(), 0_u64, false),
        move |(mut inner, seen, finished)| {
            let flag = flag.clone();
            let key = key.clone();
            async move {
                if finished {
                    return None;
                }
                match inner.next().await? {
                    Ok(chunk) => {
                        let next = u64::try_from(chunk.len())
                            .ok()
                            .and_then(|length| seen.checked_add(length))
                            .filter(|next| *next <= limit);
                        match next {
                            Some(next) => Some((Ok(chunk), (inner, next, false))),
                            None => {
                                flag.store(true, Ordering::SeqCst);
                                Some((
                                    Err(StorageError::PreconditionFailed {
                                        key,
                                        condition: "upload exceeds the ticket byte count"
                                            .to_owned(),
                                    }),
                                    (inner, seen, true),
                                ))
                            }
                        }
                    }
                    Err(error) => Some((Err(error), (inner, seen, true))),
                }
            }
        },
    );
    let bounded = Box::pin(bounded);
    let body = match size_hint {
        Some(size_hint) => StorageByteStream::with_size_hint(bounded, size_hint),
        None => StorageByteStream::new(bounded),
    };
    (body, exceeded)
}
