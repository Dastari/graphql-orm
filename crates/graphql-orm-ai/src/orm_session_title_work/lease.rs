use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::Duration;

use super::records::{lease_from_record, load_active_claim, validate_safe_error_code};
use super::service::OrmAiSessionTitleWorkService;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSessionTitleWorkRecord, AiSessionTitleWorkRecordWhereInput,
    UpdateAiSessionTitleWorkRecordInput,
};
use crate::{AiError, AiSessionTitleWorkClaim};

impl OrmAiSessionTitleWorkService {
    pub(super) async fn heartbeat_impl(
        &self,
        claim: &AiSessionTitleWorkClaim,
    ) -> Result<AiSessionTitleWorkClaim, AiError> {
        let now = canonical_second(self.clock.now());
        let expiry = now
            .checked_add(self.limits.lease_ttl)
            .ok_or_else(|| AiError::InvalidConfiguration("title-work lease overflow".to_owned()))?;
        let claim = claim.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_active_claim(tx, &claim, now).await?;
                    let outcome = tx
                        .compare_and_swap::<AiSessionTitleWorkRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionTitleWorkRecordWhereInput::default(),
                            UpdateAiSessionTitleWorkRecordInput {
                                lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    lease_from_record(&updated)
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn schedule_retry_impl(
        &self,
        claim: &AiSessionTitleWorkClaim,
        delay: Duration,
        error_code: String,
    ) -> Result<(), AiError> {
        validate_safe_error_code(&error_code)?;
        if delay.is_negative()
            || delay > self.limits.maximum_retry_delay
            || claim.retry_count >= self.limits.maximum_retries
        {
            return Err(AiError::InvalidInput("invalid title-work retry".to_owned()));
        }
        let now = canonical_second(self.clock.now());
        let eligible_at = now
            .checked_add(delay)
            .ok_or_else(|| AiError::InvalidConfiguration("title-work retry overflow".to_owned()))?;
        let claim = claim.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_active_claim(tx, &claim, now).await?;
                    let retry_count = current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let outcome = tx
                        .compare_and_swap::<AiSessionTitleWorkRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionTitleWorkRecordWhereInput::default(),
                            UpdateAiSessionTitleWorkRecordInput {
                                state: Some("retry_scheduled".to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                retry_count: Some(retry_count),
                                next_attempt_at: Some(Some(eligible_at.unix_timestamp())),
                                error_code: Some(Some(error_code)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        Ok(())
                    } else {
                        Err(OrmPublicError::new(OrmErrorCode::Conflict))
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn update_terminal_failure(
        &self,
        claim: &AiSessionTitleWorkClaim,
        error_code: String,
    ) -> Result<(), AiError> {
        validate_safe_error_code(&error_code)?;
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_active_claim(tx, &claim, now).await?;
                    let outcome = tx
                        .compare_and_swap::<AiSessionTitleWorkRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionTitleWorkRecordWhereInput::default(),
                            UpdateAiSessionTitleWorkRecordInput {
                                state: Some("failed".to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                next_attempt_at: Some(None),
                                error_code: Some(Some(error_code)),
                                completed_at: Some(Some(now.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        Ok(())
                    } else {
                        Err(OrmPublicError::new(OrmErrorCode::Conflict))
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }
}
