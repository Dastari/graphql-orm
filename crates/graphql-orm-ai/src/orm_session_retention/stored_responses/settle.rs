//! Generation-fenced transactional settlement and retry backoff calculation
//! after a claimed stored-response deletion attempt.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiSessionRetentionService;
use super::state::{BACKOFF, DeletionResult, IN_PROGRESS, UNCONFIRMED, insert_cleanup_audit};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiStoredProviderResponseRecord, AiStoredProviderResponseRecordWhereInput,
    UpdateAiStoredProviderResponseRecordInput,
};
use crate::{AiError, AiStoredResponseCleanupLimits};

/// Delay before a row the installed boundary does not own is offered again.
const UNROUTED_RETRY_SECONDS: i64 = 3_600;

fn retry_at(attempts: i64, now: i64) -> Result<i64, AiError> {
    let shift = u32::try_from(attempts.clamp(0, 6)).unwrap_or(6);
    let delay = 60_i64.checked_shl(shift).unwrap_or(3_600).min(3_600);
    now.checked_add(delay).ok_or(AiError::PersistenceFailed)
}

impl OrmAiSessionRetentionService {
    /// Settles one claimed deletion. Returns `None` when the claim was
    /// superseded, otherwise the settled result.
    pub(super) async fn finish_stored_response(
        &self,
        claimed: &AiStoredProviderResponseRecord,
        result: DeletionResult,
        now: i64,
        limits: AiStoredResponseCleanupLimits,
    ) -> Result<Option<DeletionResult>, AiError> {
        let id = claimed.id;
        let version = claimed.row_version;
        let generation = claimed.cleanup_generation;
        let confirmed = result == DeletionResult::Confirmed;
        let unrouted = result == DeletionResult::Unrouted;
        let terminal = result == DeletionResult::Unconfirmed
            && claimed.provider_delete_attempts >= i64::from(limits.maximum_delete_attempts());
        let next_attempt_at = if unrouted {
            now.checked_add(UNROUTED_RETRY_SECONDS)
                .ok_or(AiError::PersistenceFailed)?
        } else {
            retry_at(claimed.provider_delete_attempts, now)?
        };
        // Nothing was sent for an unrouted row, so its attempt is returned.
        let attempts_after = if unrouted {
            claimed.provider_delete_attempts.saturating_sub(1).max(0)
        } else {
            claimed.provider_delete_attempts
        };
        let correlation_id = format!("stored-response-cleanup:{id}:{generation}");
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                let correlation_id = correlation_id.clone();
                Box::pin(async move {
                    let Some(current) = tx
                        .find_by_id::<AiStoredProviderResponseRecord>(&id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(None);
                    };
                    if current.row_version != version
                        || current.cleanup_generation != generation
                        || current.cleanup_state != IN_PROGRESS
                    {
                        return Ok(None);
                    }
                    if confirmed {
                        if !tx
                            .delete_by_id::<AiStoredProviderResponseRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            return Ok(None);
                        }
                        insert_cleanup_audit(tx, id, "succeeded", correlation_id).await?;
                        return Ok(Some(DeletionResult::Confirmed));
                    }
                    let update = if terminal {
                        UpdateAiStoredProviderResponseRecordInput {
                            cleanup_state: Some(UNCONFIRMED.to_owned()),
                            cleanup_lease_expires_at: Some(None),
                            cleanup_next_attempt_at: Some(None),
                            ..Default::default()
                        }
                    } else {
                        UpdateAiStoredProviderResponseRecordInput {
                            cleanup_state: Some(BACKOFF.to_owned()),
                            cleanup_lease_expires_at: Some(None),
                            cleanup_next_attempt_at: Some(Some(next_attempt_at)),
                            provider_delete_attempts: Some(attempts_after),
                            ..Default::default()
                        }
                    };
                    let outcome = tx
                        .compare_and_swap::<AiStoredProviderResponseRecord>(
                            &id,
                            version,
                            AiStoredProviderResponseRecordWhereInput::default(),
                            update,
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Ok(None);
                    }
                    insert_cleanup_audit(
                        tx,
                        id,
                        if terminal {
                            "unconfirmed"
                        } else if unrouted {
                            "unrouted"
                        } else {
                            "failed"
                        },
                        correlation_id,
                    )
                    .await?;
                    Ok(Some(result))
                })
            })
            .await
            .map_err(map_transaction)
    }
}
