//! Provider-session cleanup retry backoff and exhaustion scheduling.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::Duration;

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{validate_cleanup_claim, validate_reason_code};
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::{AiError, AiProviderSessionCleanupClaim, AiProviderSessionState};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn schedule_cleanup_retry_inner(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        delay: Duration,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        if !delay.is_positive() || delay > self.limits.maximum_retry_delay() {
            return Err(AiError::InvalidInput(
                "invalid provider-session cleanup retry".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        let maximum_retries = self.limits.maximum_retries();
        let maximum_delay = self.limits.maximum_retry_delay();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let record = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_cleanup_claim(&record, &claim, now)?;
                    let retry_count = record.cleanup_retry_count;
                    let exhausted = retry_count > i64::from(maximum_retries);
                    let retry_delay = delay
                        .max(Duration::minutes(1))
                        .saturating_mul(1_i32 << (retry_count - 1).clamp(0, 30) as u32)
                        .min(maximum_delay);
                    let next_attempt_at = if exhausted {
                        None
                    } else {
                        Some(
                            now.checked_add(retry_delay)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                                .unix_timestamp(),
                        )
                    };
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &record.id,
                            record.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            UpdateAiProviderSessionBindingRecordInput {
                                state: Some(
                                    if exhausted {
                                        AiProviderSessionState::CleanupExhausted
                                    } else {
                                        AiProviderSessionState::CleanupBackoff
                                    }
                                    .as_str()
                                    .to_owned(),
                                ),
                                cleanup_owner: Some(None),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_retry_count: Some(retry_count),
                                cleanup_next_attempt_at: Some(next_attempt_at),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        append_audit(
                            tx,
                            if exhausted {
                                "ai.provider_session.cleanup_exhausted"
                            } else {
                                "ai.provider_session.cleanup_retry_scheduled"
                            },
                            record.id,
                            &reason_code,
                            record.last_run_id.unwrap_or(record.session_id),
                            now,
                        )
                        .await
                    } else {
                        Err(OrmPublicError::new(OrmErrorCode::Conflict))
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }
}
