use std::collections::BTreeMap;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::cleanup::cleanup_retry_facts;
use super::service::OrmAiAttachmentService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_session_retention::{
    session_scope as retention_session_scope, valid_policy as valid_session_retention_policy,
    validate_attachment as validate_retention_attachment,
    validate_attachment_artifact as validate_retention_artifact,
    validate_session as validate_retention_session,
};
use crate::orm_support::{map_orm, map_transaction};
use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentArtifactRecordWhereInput, AiAttachmentRecord,
    AiAuditEventRecord, AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput,
    AiSessionRecord, CreateAiAuditEventRecordInput, UpdateAiAttachmentArtifactRecordInput,
};
use crate::{AiError, AiProviderFileDeletionRequest, ProviderKind, valid_safe_reference};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ArtifactCleanupOutcome {
    Absent,
    LocalUnconfirmed,
    ProviderUnconfirmed,
}

impl OrmAiAttachmentService {
    pub(super) async fn artifact_cleanup_candidates(
        &self,
        now: i64,
    ) -> Result<Vec<AiAttachmentArtifactRecord>, AiError> {
        let limit = i64::from(self.cleanup_limits.maximum_batch_size);
        let queries = [
            AiAttachmentArtifactRecordWhereInput {
                cleanup_state: Some(StringFilter {
                    eq: Some(
                        AttachmentArtifactCleanupState::CleanupRequired
                            .as_str()
                            .to_owned(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentArtifactRecordWhereInput {
                cleanup_state: Some(StringFilter {
                    eq: Some(
                        AttachmentArtifactCleanupState::CleanupBackoff
                            .as_str()
                            .to_owned(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentArtifactRecordWhereInput {
                cleanup_state: Some(StringFilter {
                    eq: Some(
                        AttachmentArtifactCleanupState::CleanupInProgress
                            .as_str()
                            .to_owned(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        let mut candidates = BTreeMap::new();
        for query in queries {
            if candidates.len() >= self.cleanup_limits.maximum_batch_size as usize {
                break;
            }
            let connection = {
                let filter = query;
                crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    KeysetConnectionInput {
                        first: Some(limit),
                        ..Default::default()
                    },
                    move |chunk| {
                        AiAttachmentArtifactRecord::keyset_connection_page(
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
                if is_artifact_cleanup_eligible(&edge.node, now) {
                    candidates.entry(edge.node.id).or_insert(edge.node);
                }
            }
        }
        let mut candidates = candidates.into_values().collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| (candidate.created_at, candidate.id));
        candidates.truncate(self.cleanup_limits.maximum_batch_size as usize);
        Ok(candidates)
    }

    pub(super) async fn claim_artifact_cleanup(
        &self,
        candidate: &AiAttachmentArtifactRecord,
        now: i64,
    ) -> Result<Option<AiAttachmentArtifactRecord>, AiError> {
        let id = candidate.id;
        let cleanup_expires_at = now
            .checked_add(self.cleanup_limits.cleanup_lease_ttl.whole_seconds())
            .ok_or_else(|| {
                AiError::InvalidConfiguration("artifact cleanup expiry overflow".to_owned())
            })?;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let Some(current) = tx
                        .find_by_id::<AiAttachmentArtifactRecord>(&id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(None);
                    };
                    validate_retention_artifact(&current, current.attachment_id)?;
                    if !is_artifact_cleanup_eligible(&current, now) {
                        return Ok(None);
                    }
                    let Some(attachment) = tx
                        .find_by_id::<AiAttachmentRecord>(&current.attachment_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    };
                    validate_retention_attachment(&attachment, attachment.session_id)?;
                    let Some(session) = tx
                        .find_by_id::<AiSessionRecord>(&attachment.session_id)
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
                    if current.provider_reference.is_some() && !policy.provider_file_delete_required
                    {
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
                    let generation = current
                        .cleanup_generation
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiAttachmentArtifactRecord>(
                            &id,
                            current.row_version,
                            AiAttachmentArtifactRecordWhereInput {
                                attachment_id: Some(UuidFilter {
                                    eq: Some(attachment.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiAttachmentArtifactRecordInput {
                                cleanup_state: Some(Some(
                                    AttachmentArtifactCleanupState::CleanupInProgress
                                        .as_str()
                                        .to_owned(),
                                )),
                                cleanup_generation: Some(Some(generation)),
                                cleanup_lease_expires_at: Some(Some(cleanup_expires_at)),
                                cleanup_next_attempt_at: Some(None),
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

    pub(super) async fn finish_artifact_cleanup(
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

    pub(super) async fn cleanup_artifact_external_objects(
        &self,
        claimed: &mut AiAttachmentArtifactRecord,
        now: i64,
    ) -> Result<ArtifactCleanupOutcome, AiError> {
        if let Some(reference) = claimed.blob_reference.as_deref()
            && !self.delete_blob_if_present(reference).await
        {
            return Ok(ArtifactCleanupOutcome::LocalUnconfirmed);
        }
        let Some(reference) = claimed.provider_reference.clone() else {
            return Ok(ArtifactCleanupOutcome::Absent);
        };
        if claimed.provider_delete_attempts.unwrap_or(0)
            >= i64::from(self.cleanup_limits.maximum_provider_delete_attempts)
        {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        }
        let Some(service) = &self.provider_file_deletion else {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        };
        let Some(provider_kind) = claimed
            .provider_kind
            .as_deref()
            .and_then(parse_provider_kind)
        else {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        };
        let Some(profile) = claimed
            .provider_profile_id
            .clone()
            .filter(|id| valid_safe_reference(id, 200))
        else {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        };
        let previous = claimed.provider_delete_requested_at.is_some();
        let attempts = claimed
            .provider_delete_attempts
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(AiError::PersistenceFailed)?;
        let id = claimed.id;
        let version = claimed.row_version;
        // Commit intent before the network call. Never send from a stale cleanup fence.
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.compare_and_swap::<AiAttachmentArtifactRecord>(
                        &id,
                        version,
                        AiAttachmentArtifactRecordWhereInput {
                            cleanup_state: Some(StringFilter {
                                eq: Some(
                                    AttachmentArtifactCleanupState::CleanupInProgress
                                        .as_str()
                                        .to_owned(),
                                ),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        UpdateAiAttachmentArtifactRecordInput {
                            provider_delete_requested_at: Some(Some(now)),
                            provider_delete_attempts: Some(Some(attempts)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        *claimed = match updated {
            ConditionalUpdateOutcome::Updated(row) => row,
            _ => return Err(AiError::Conflict),
        };
        let request = AiProviderFileDeletionRequest::new(
            claimed.id,
            claimed.attachment_id,
            claimed.artifact_kind.clone(),
            provider_kind,
            profile,
            reference,
        )
        .with_cleanup_evidence(previous, claimed.provider_expires_at, now);
        Ok(
            if service.delete_and_confirm_absent(&request).await.is_ok() {
                ArtifactCleanupOutcome::Absent
            } else {
                ArtifactCleanupOutcome::ProviderUnconfirmed
            },
        )
    }
}

fn parse_provider_kind(value: &str) -> Option<ProviderKind> {
    match value {
        "openai" => Some(ProviderKind::OpenAi),
        "anthropic" => Some(ProviderKind::Anthropic),
        "xai" => Some(ProviderKind::Xai),
        "ollama" => Some(ProviderKind::Ollama),
        "openai_compatible" => Some(ProviderKind::OpenAiCompatible),
        "local_harness" => Some(ProviderKind::LocalHarness),
        "chat_completions" => Some(ProviderKind::ChatCompletions),
        _ => None,
    }
}

fn is_artifact_cleanup_eligible(record: &AiAttachmentArtifactRecord, now: i64) -> bool {
    match record
        .cleanup_state
        .as_deref()
        .and_then(AttachmentArtifactCleanupState::from_persisted)
    {
        Some(AttachmentArtifactCleanupState::CleanupRequired) => true,
        Some(AttachmentArtifactCleanupState::CleanupBackoff) => record
            .cleanup_next_attempt_at
            .is_some_and(|next_attempt_at| next_attempt_at <= now),
        Some(AttachmentArtifactCleanupState::CleanupInProgress) => record
            .cleanup_lease_expires_at
            .is_some_and(|expires_at| expires_at <= now),
        _ => false,
    }
}
