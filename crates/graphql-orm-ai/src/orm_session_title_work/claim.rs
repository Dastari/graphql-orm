use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::records::{
    lease_from_record, stored_reference_is_delegated, validate_work_record, work_is_eligible,
};
use super::service::OrmAiSessionTitleWorkService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, validate_worker_id};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSessionRecord, AiSessionTitleWorkRecord, AiSessionTitleWorkRecordWhereInput,
    UpdateAiSessionTitleWorkRecordInput,
};
use crate::{AiError, AiSessionTitleWorkClaim};

impl OrmAiSessionTitleWorkService {
    pub(super) async fn claim_next_impl(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiSessionTitleWorkClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.claim_once(worker_id.to_owned(), now).await {
                Ok(claim) => return Ok(claim),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "claiming title work preserves the ORM failure for lease retry classification"
    )]
    async fn claim_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
    ) -> Result<Option<AiSessionTitleWorkClaim>, TransactionError> {
        let expiry = now.checked_add(self.limits.lease_ttl).ok_or_else(|| {
            TransactionError::Rejected(OrmPublicError::new(OrmErrorCode::InternalError))
        })?;
        let limit = i64::try_from(self.limits.maximum_candidate_scan).map_err(|_| {
            TransactionError::Rejected(OrmPublicError::new(OrmErrorCode::InvalidInput))
        })?;
        let filter_time = i32::try_from(now.unix_timestamp()).map_err(|_| {
            TransactionError::Rejected(OrmPublicError::new(OrmErrorCode::InternalError))
        })?;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let mut candidates = tx
                        .query::<AiSessionTitleWorkRecord>()
                        .filter(AiSessionTitleWorkRecordWhereInput {
                            state: Some(StringFilter {
                                in_list: Some(vec![
                                    "queued".to_owned(),
                                    "retry_scheduled".to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            next_attempt_at: Some(IntFilter {
                                lte: Some(filter_time),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let mut expired_leases = tx
                        .query::<AiSessionTitleWorkRecord>()
                        .filter(AiSessionTitleWorkRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("leased".to_owned()),
                                ..Default::default()
                            }),
                            lease_expires_at: Some(IntFilter {
                                lte: Some(filter_time),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    candidates.append(&mut expired_leases);
                    candidates.sort_by_key(|candidate| (candidate.created_at, candidate.id));
                    candidates.truncate(
                        usize::try_from(limit)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                    );
                    for candidate in candidates {
                        validate_work_record(&candidate)?;
                        if !work_is_eligible(&candidate, now.unix_timestamp()) {
                            continue;
                        }
                        if stored_reference_is_delegated(&candidate)? {
                            // Legacy title work queued with a delegated or
                            // sessionless reference is closed before any
                            // lease, resolution, decryption or generation.
                            let outcome = tx
                                .compare_and_swap::<AiSessionTitleWorkRecord>(
                                    &candidate.id,
                                    candidate.row_version,
                                    AiSessionTitleWorkRecordWhereInput::default(),
                                    UpdateAiSessionTitleWorkRecordInput {
                                        state: Some("failed".to_owned()),
                                        lease_owner: Some(None),
                                        lease_expires_at: Some(None),
                                        next_attempt_at: Some(None),
                                        error_code: Some(Some(
                                            crate::principal_projection::DELEGATED_REFERENCE_CODE
                                                .to_owned(),
                                        )),
                                        completed_at: Some(Some(now.unix_timestamp())),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            continue;
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&candidate.session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.deleted_at.is_some()
                            || matches!(session.state.as_str(), "deleting" | "deleted")
                            || session.title_source != "default"
                            || session.title_revision != candidate.expected_title_revision
                        {
                            let outcome = tx
                                .compare_and_swap::<AiSessionTitleWorkRecord>(
                                    &candidate.id,
                                    candidate.row_version,
                                    AiSessionTitleWorkRecordWhereInput::default(),
                                    UpdateAiSessionTitleWorkRecordInput {
                                        state: Some("superseded".to_owned()),
                                        lease_owner: Some(None),
                                        lease_expires_at: Some(None),
                                        next_attempt_at: Some(None),
                                        completed_at: Some(Some(now.unix_timestamp())),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            return Ok(None);
                        }
                        let generation = candidate
                            .lease_generation
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let outcome = tx
                            .compare_and_swap::<AiSessionTitleWorkRecord>(
                                &candidate.id,
                                candidate.row_version,
                                AiSessionTitleWorkRecordWhereInput::default(),
                                UpdateAiSessionTitleWorkRecordInput {
                                    state: Some("leased".to_owned()),
                                    lease_owner: Some(Some(worker_id.clone())),
                                    lease_generation: Some(generation),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    next_attempt_at: Some(None),
                                    error_code: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        };
                        return lease_from_record(&updated).map(Some);
                    }
                    Ok(None)
                })
            })
            .await
    }
}
