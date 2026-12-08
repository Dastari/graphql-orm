use std::collections::BTreeMap;

use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::artifact_cleanup::ArtifactCleanupOutcome;
use super::service::OrmAiAttachmentService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_session_retention::{
    attachment_retention_cleanup_pending, session_scope as retention_session_scope,
    valid_policy as valid_session_retention_policy, validate_session as validate_retention_session,
};
use crate::orm_support::{map_orm, map_transaction};
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiAuditEventRecord, AiRetentionPolicyRecord,
    AiRetentionPolicyRecordWhereInput, AiSessionRecord, CreateAiAuditEventRecordInput,
    UpdateAiAttachmentRecordInput,
};
use crate::{AiAttachmentCleanupReport, AiAttachmentCleanupService, AiError};

impl OrmAiAttachmentService {
    async fn cleanup_candidates(
        &self,
        now: i64,
        maximum_batch_size: u32,
    ) -> Result<Vec<AiAttachmentRecord>, AiError> {
        let limit = i64::from(maximum_batch_size);
        let queries = [
            AiAttachmentRecordWhereInput {
                quarantine_state: Some(StringFilter {
                    eq: Some(AttachmentQuarantineState::PendingUpload.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentRecordWhereInput {
                quarantine_state: Some(StringFilter {
                    eq: Some(AttachmentQuarantineState::Uploading.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentRecordWhereInput {
                quarantine_state: Some(StringFilter {
                    eq: Some(AttachmentQuarantineState::Deleting.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentRecordWhereInput {
                processing_state: Some(StringFilter {
                    in_list: Some(vec![
                        AttachmentProcessingState::CleanupRequired
                            .as_str()
                            .to_owned(),
                        AttachmentProcessingState::CleanupBackoff
                            .as_str()
                            .to_owned(),
                        AttachmentProcessingState::CleanupInProgress
                            .as_str()
                            .to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        let mut candidates = BTreeMap::new();
        for query in queries {
            if candidates.len() >= maximum_batch_size as usize {
                break;
            }
            let connection = {
                let filter = query;
                crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    KeysetConnectionInput {
                        last: Some(limit),
                        ..Default::default()
                    },
                    move |chunk| {
                        AiAttachmentRecord::keyset_connection_page(
                            &self.database,
                            filter.clone(),
                            chunk,
                        )
                    },
                )
            }
            .await
            .map_err(map_orm)?;
            for edge in connection.edges {
                if is_cleanup_eligible(&edge.node, now) {
                    candidates.entry(edge.node.id).or_insert(edge.node);
                }
            }
        }
        let mut candidates = candidates.into_values().collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| (candidate.created_at, candidate.id));
        candidates.truncate(maximum_batch_size as usize);
        Ok(candidates)
    }

    async fn claim_cleanup(
        &self,
        candidate: &AiAttachmentRecord,
        now: i64,
    ) -> Result<Option<AiAttachmentRecord>, AiError> {
        let id = candidate.id;
        let cleanup_expires_at = now
            .checked_add(self.cleanup_limits.cleanup_lease_ttl.whole_seconds())
            .ok_or_else(|| {
                AiError::InvalidConfiguration("attachment cleanup expiry overflow".to_owned())
            })?;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let Some(current) = tx
                        .find_by_id::<AiAttachmentRecord>(&id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(None);
                    };
                    if !is_cleanup_eligible(&current, now) {
                        return Ok(None);
                    }
                    if attachment_retention_cleanup_pending(&current) {
                        let Some(session) = tx
                            .find_by_id::<AiSessionRecord>(&current.session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        };
                        validate_retention_session(&session)?;
                        if session.state != "deleting" {
                            return Ok(None);
                        }
                        let scope = retention_session_scope(&session);
                        let scope_key = crate::ai_scope_key(&scope);
                        let policies = tx
                            .query::<AiRetentionPolicyRecord>()
                            .filter(AiRetentionPolicyRecordWhereInput {
                                scope_key: Some(StringFilter {
                                    eq: Some(scope_key.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if policies.len() > 1 {
                            return Err(OrmPublicError::new(
                                OrmErrorCode::AuthorizationMisconfigured,
                            ));
                        }
                        let Some(policy) = policies.into_iter().next() else {
                            return Ok(None);
                        };
                        if !valid_session_retention_policy(&policy, &scope, &scope_key) {
                            return Ok(None);
                        }
                        let deleted_at = session
                            .deleted_at
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let cutoff = deleted_at
                            .checked_add(policy.deleted_content_purge_seconds)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if cutoff > now {
                            return Ok(None);
                        }
                    }
                    let generation = current
                        .cleanup_generation
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &id,
                            current.row_version,
                            AiAttachmentRecordWhereInput::default(),
                            UpdateAiAttachmentRecordInput {
                                upload_token_hash: Some(None),
                                processing_state: Some(
                                    AttachmentProcessingState::CleanupInProgress
                                        .as_str()
                                        .to_owned(),
                                ),
                                processing_expires_at: Some(None),
                                cleanup_generation: Some(Some(generation)),
                                cleanup_lease_expires_at: Some(Some(cleanup_expires_at)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(record) => Ok(Some(record)),
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            Ok(None)
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn delete_blob_if_present(&self, reference: &str) -> bool {
        match self.blob_store.blob_exists(reference).await {
            Ok(false) => true,
            Ok(true) => match self.blob_store.delete_blob(reference).await {
                Ok(()) => self
                    .blob_store
                    .blob_exists(reference)
                    .await
                    .is_ok_and(|exists| !exists),
                Err(_) => self
                    .blob_store
                    .blob_exists(reference)
                    .await
                    .is_ok_and(|exists| !exists),
            },
            Err(_) => false,
        }
    }

    async fn finish_cleanup(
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

#[async_trait]
impl AiAttachmentCleanupService for OrmAiAttachmentService {
    async fn cleanup_once(&self) -> Result<AiAttachmentCleanupReport, AiError> {
        let now = self.clock.now().unix_timestamp();
        let artifact_candidates = self.artifact_cleanup_candidates(now).await?;
        let mut report = AiAttachmentCleanupReport {
            artifacts_examined: u32::try_from(artifact_candidates.len()).unwrap_or(u32::MAX),
            ..Default::default()
        };
        for candidate in artifact_candidates {
            let Some(mut claimed) = self.claim_artifact_cleanup(&candidate, now).await? else {
                report.artifacts_deferred = report.artifacts_deferred.saturating_add(1);
                continue;
            };
            let external = match self
                .cleanup_artifact_external_objects(&mut claimed, now)
                .await
            {
                Ok(outcome) => outcome,
                Err(AiError::Conflict) => {
                    report.artifacts_deferred = report.artifacts_deferred.saturating_add(1);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let terminal = external == ArtifactCleanupOutcome::ProviderUnconfirmed
                && claimed.provider_delete_attempts.unwrap_or(0)
                    >= i64::from(self.cleanup_limits.maximum_provider_delete_attempts);
            if !self
                .finish_artifact_cleanup(&claimed, external, now)
                .await?
            {
                report.artifacts_deferred = report.artifacts_deferred.saturating_add(1);
            } else if external == ArtifactCleanupOutcome::Absent {
                report.artifacts_cleaned = report.artifacts_cleaned.saturating_add(1);
            } else if terminal {
                tracing::warn!(
                    code = "provider_cleanup_attempts_exhausted",
                    outcome = "cleanup_unconfirmed",
                    "provider artifact absence remains unconfirmed"
                );
                report.artifacts_unconfirmed = report.artifacts_unconfirmed.saturating_add(1);
            } else {
                report.artifacts_failed = report.artifacts_failed.saturating_add(1);
            }
        }
        let remaining = self
            .cleanup_limits
            .maximum_batch_size
            .saturating_sub(report.artifacts_examined);
        if remaining == 0 {
            return Ok(report);
        }
        let candidates = self.cleanup_candidates(now, remaining).await?;
        report.examined = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
        for candidate in candidates {
            let Some(claimed) = self.claim_cleanup(&candidate, now).await? else {
                report.deferred = report.deferred.saturating_add(1);
                continue;
            };
            let mut storage_deleted = true;
            for reference in [
                claimed.blob_reference.as_deref(),
                claimed.quarantine_blob_reference.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                storage_deleted &= self.delete_blob_if_present(reference).await;
            }
            if !self.finish_cleanup(&claimed, storage_deleted, now).await? {
                report.deferred = report.deferred.saturating_add(1);
            } else if storage_deleted {
                report.cleaned = report.cleaned.saturating_add(1);
            } else {
                report.failed = report.failed.saturating_add(1);
            }
        }
        Ok(report)
    }
}

fn is_cleanup_eligible(record: &AiAttachmentRecord, now: i64) -> bool {
    let retention_cleanup = attachment_retention_cleanup_pending(record);
    if (record.message_id.is_some() || record.deleted_at.is_some()) && !retention_cleanup {
        return false;
    }
    match AttachmentProcessingState::from_persisted(&record.processing_state) {
        Some(
            AttachmentProcessingState::CleanupRequired
            | AttachmentProcessingState::RetentionCleanupRequired,
        ) => true,
        Some(AttachmentProcessingState::CleanupBackoff) => record
            .cleanup_next_attempt_at
            .is_some_and(|next_attempt_at| next_attempt_at <= now),
        Some(AttachmentProcessingState::CleanupInProgress) => record
            .cleanup_lease_expires_at
            .is_some_and(|expires_at| expires_at <= now),
        _ => match AttachmentQuarantineState::from_persisted(&record.quarantine_state) {
            Some(AttachmentQuarantineState::PendingUpload) => record
                .upload_expires_at
                .is_some_and(|expires_at| expires_at <= now),
            Some(AttachmentQuarantineState::Uploading) => record
                .processing_expires_at
                .or(record.upload_expires_at)
                .is_some_and(|expires_at| expires_at <= now),
            Some(AttachmentQuarantineState::Deleting) => record
                .processing_expires_at
                .is_none_or(|expires_at| expires_at <= now),
            _ => false,
        },
    }
}

pub(super) fn cleanup_retry_facts(
    retry_count: Option<i64>,
    now: i64,
) -> Result<(i64, i64), AiError> {
    let next_retry_count = retry_count
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(AiError::PersistenceFailed)?;
    let retry_shift = u32::try_from(next_retry_count.min(6)).unwrap_or(6);
    let retry_delay_seconds = 60_i64.checked_shl(retry_shift).unwrap_or(3_600).min(3_600);
    let next_attempt_at = now
        .checked_add(retry_delay_seconds)
        .ok_or(AiError::PersistenceFailed)?;
    Ok((next_retry_count, next_attempt_at))
}
