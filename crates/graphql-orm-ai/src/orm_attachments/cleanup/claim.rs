use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiAttachmentService;
use super::eligibility::is_cleanup_eligible;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_session_retention::{
    attachment_retention_cleanup_pending, session_scope as retention_session_scope,
    valid_policy as valid_session_retention_policy, validate_session as validate_retention_session,
};
use crate::orm_support::map_transaction;
use crate::persisted_state::AttachmentProcessingState;
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiRetentionPolicyRecord,
    AiRetentionPolicyRecordWhereInput, AiSessionRecord, UpdateAiAttachmentRecordInput,
};

impl OrmAiAttachmentService {
    pub(super) async fn claim_cleanup(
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
}
