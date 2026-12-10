//! Transactional lease claim and retention-policy gating for artifact cleanup.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiAttachmentService;
use super::eligibility::is_artifact_cleanup_eligible;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_session_retention::{
    session_scope as retention_session_scope, valid_policy as valid_session_retention_policy,
    validate_attachment as validate_retention_attachment,
    validate_attachment_artifact as validate_retention_artifact,
    validate_session as validate_retention_session,
};
use crate::orm_support::map_transaction;
use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentArtifactRecordWhereInput, AiAttachmentRecord,
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput, AiSessionRecord,
    UpdateAiAttachmentArtifactRecordInput,
};

impl OrmAiAttachmentService {
    pub(in super::super) async fn claim_artifact_cleanup(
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
}
