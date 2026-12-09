//! Generation-fenced transactional claiming for released stored provider
//! responses before outbound deletion requests.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiSessionRetentionService;
use super::state::{
    BACKOFF, DELETE_REQUIRED, IN_PROGRESS, StoredResponseClaim, UNCONFIRMED, insert_cleanup_audit,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiStoredProviderResponseRecord, AiStoredProviderResponseRecordWhereInput,
    UpdateAiStoredProviderResponseRecordInput,
};
use crate::{AiError, AiStoredResponseCleanupLimits};

impl OrmAiSessionRetentionService {
    pub(super) async fn claim_stored_response(
        &self,
        candidate: &AiStoredProviderResponseRecord,
        now: i64,
        limits: AiStoredResponseCleanupLimits,
    ) -> Result<StoredResponseClaim, AiError> {
        let id = candidate.id;
        let lease_expires_at = now
            .checked_add(limits.cleanup_lease_ttl().whole_seconds())
            .ok_or(AiError::PersistenceFailed)?;
        let maximum_attempts = i64::from(limits.maximum_delete_attempts());
        let correlation_id = format!("stored-response-cleanup:{id}");
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                let correlation_id = correlation_id.clone();
                Box::pin(async move {
                    let Some(current) = tx
                        .find_by_id::<AiStoredProviderResponseRecord>(&id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(StoredResponseClaim::Deferred);
                    };
                    let due = match current.cleanup_state.as_str() {
                        DELETE_REQUIRED => true,
                        BACKOFF => current
                            .cleanup_next_attempt_at
                            .is_some_and(|due| due <= now),
                        IN_PROGRESS => current
                            .cleanup_lease_expires_at
                            .is_some_and(|expiry| expiry <= now),
                        _ => false,
                    };
                    if !due {
                        return Ok(StoredResponseClaim::Deferred);
                    }
                    let generation = current
                        .cleanup_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let fence = AiStoredProviderResponseRecordWhereInput {
                        cleanup_state: Some(StringFilter {
                            eq: Some(current.cleanup_state.clone()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    if current.provider_delete_attempts >= maximum_attempts {
                        // An interrupted last attempt: the bound is spent.
                        let outcome = tx
                            .compare_and_swap::<AiStoredProviderResponseRecord>(
                                &id,
                                current.row_version,
                                fence,
                                UpdateAiStoredProviderResponseRecordInput {
                                    cleanup_state: Some(UNCONFIRMED.to_owned()),
                                    cleanup_generation: Some(generation),
                                    cleanup_lease_expires_at: Some(None),
                                    cleanup_next_attempt_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                            return Ok(StoredResponseClaim::Deferred);
                        }
                        insert_cleanup_audit(tx, id, "unconfirmed", correlation_id).await?;
                        return Ok(StoredResponseClaim::Unconfirmed);
                    }
                    let previous = current.provider_delete_requested_at.is_some();
                    let attempts = current
                        .provider_delete_attempts
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    // Intent and attempt count commit with the claim, before
                    // any request is sent.
                    let outcome = tx
                        .compare_and_swap::<AiStoredProviderResponseRecord>(
                            &id,
                            current.row_version,
                            fence,
                            UpdateAiStoredProviderResponseRecordInput {
                                cleanup_state: Some(IN_PROGRESS.to_owned()),
                                cleanup_generation: Some(generation),
                                cleanup_lease_expires_at: Some(Some(lease_expires_at)),
                                cleanup_next_attempt_at: Some(None),
                                provider_delete_requested_at: Some(Some(now)),
                                provider_delete_attempts: Some(attempts),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(claimed) => {
                            Ok(StoredResponseClaim::Send(Box::new(claimed), previous))
                        }
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            Ok(StoredResponseClaim::Deferred)
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }
}
