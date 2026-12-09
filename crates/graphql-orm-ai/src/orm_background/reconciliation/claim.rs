use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, OrderDirection, TransactionError, TransactionMode,
};
use time::OffsetDateTime;

use super::super::graph::{
    claim_from_records, load_background_claim_graph, validate_active_reconciliation_record,
    validate_claimable_submission,
};
use super::super::receipts::match_background_receipt;
use super::super::types::{AiOpenAiBackgroundReconciliationClaim, BackgroundSubmissionState};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, validate_worker_id};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordOrderByInput,
    AiProviderBackgroundSubmissionRecordWhereInput, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Claims the oldest eligible accepted submission or reclaims an expired
    /// reconciliation lease.
    ///
    /// The generated state-machine transaction revalidates the exact
    /// submission, run, session, original attempt, uncertain budget, and
    /// original egress allow before it CAS-increments the reconciliation
    /// generation. A verified webhook is not required and grants no priority
    /// or authority at this boundary.
    ///
    /// The returned claim still grants no provider retrieval authority. The
    /// future retrieval service must rehydrate current authority and audit a
    /// new exact egress allow before any provider request.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, malformed or conflicting
    /// durable bindings, generation/time overflow, or persistence failure.
    pub async fn claim_next(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiOpenAiBackgroundReconciliationClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let filter_time =
            i32::try_from(now.unix_timestamp()).map_err(|_| AiError::PersistenceFailed)?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .claim_once(worker_id.to_owned(), now, filter_time)
                .await
            {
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
        reason = "background claim retries use the ORM transaction failure to distinguish contention from rejection"
    )]
    async fn claim_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
        filter_time: i32,
    ) -> Result<Option<AiOpenAiBackgroundReconciliationClaim>, TransactionError> {
        let database = self.worker_database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let candidates = tx
                        .query::<AiProviderBackgroundSubmissionRecord>()
                        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
                            state: Some(StringFilter {
                                in_list: Some(vec![
                                    BackgroundSubmissionState::WaitingProvider
                                        .as_str()
                                        .to_owned(),
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            reconciliation_next_attempt_at: Some(IntFilter {
                                lte: Some(filter_time),
                                ..Default::default()
                            }),
                            reconciliation_deadline: Some(IntFilter {
                                gt: Some(filter_time),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiProviderBackgroundSubmissionRecordOrderByInput {
                            reconciliation_next_attempt_at: Some(OrderDirection::Asc),
                            created_at: Some(OrderDirection::Asc),
                            id: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(
                            i64::try_from(limits.maximum_candidate_scan)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                        )
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(current) = candidates.into_iter().next() else {
                        return Ok(None);
                    };
                    validate_claimable_submission(&current, now, limits.maximum_retries)?;
                    let graph = load_background_claim_graph(tx, &current).await?;
                    let generation = current
                        .reconciliation_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let configured_expiry = now
                        .checked_add(limits.lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                        .unix_timestamp();
                    let deadline = current
                        .reconciliation_deadline
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let expiry = configured_expiry.min(deadline);
                    if expiry <= now.unix_timestamp() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let previous_state = BackgroundSubmissionState::from_persisted(&current.state)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            AiProviderBackgroundSubmissionRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(current.state.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                state: Some(
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ),
                                reconciliation_owner: Some(Some(worker_id.clone())),
                                reconciliation_generation: Some(generation),
                                reconciliation_lease_expires_at: Some(Some(expiry)),
                                reconciliation_next_attempt_at: Some(Some(expiry)),
                                retrieval_egress_decision_id: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated = match outcome {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    validate_active_reconciliation_record(
                        &updated, &worker_id, generation, None, now,
                    )?;
                    let matched_receipt =
                        match_background_receipt(tx, &updated, limits.maximum_candidate_scan)
                            .await?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: worker_id,
                        action: "claim_provider_background_reconciliation".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: updated.id.to_string(),
                        outcome: "reconciling".to_owned(),
                        reason_code: match previous_state {
                            BackgroundSubmissionState::WaitingProvider => {
                                "eligible_submission_claimed"
                            }
                            BackgroundSubmissionState::Reconciling => {
                                "expired_reconciliation_reclaimed"
                            }
                            BackgroundSubmissionState::Prepared
                            | BackgroundSubmissionState::Completed
                            | BackgroundSubmissionState::Failed
                            | BackgroundSubmissionState::Cancelled
                            | BackgroundSubmissionState::RecoveryRequired => {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                        }
                        .to_owned(),
                        correlation_id: updated.id.to_string(),
                        causation_id: Some(updated.run_id.to_string()),
                        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    claim_from_records(&updated, graph, matched_receipt)
                        .map(Some)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
                })
            })
            .await
    }
}
