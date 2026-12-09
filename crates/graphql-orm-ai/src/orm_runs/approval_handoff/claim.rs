//! Approved run handoff claim entrypoint and bounded candidate scanning.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::claim_commit::{commit_approved_claim, expire_elapsed_approval};
use super::claim_validation::{ApprovedHandoff, validate_approved_handoff};
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::dependents::expire_unclaimable_approval;
use crate::orm_runs::fencing::{canonical_second, validate_worker_id};
use crate::orm_runs::types::{AiApprovedRunClaim, OrmAiRunService};
use crate::orm_support::map_transaction;
use crate::persistence::{AiApprovalRecord, AiApprovalRecordWhereInput};

impl OrmAiRunService {
    /// Claims one approved, unconsumed `WaitingApproval` run for immediate
    /// fresh validation and one-shot consumption.
    ///
    /// Legacy stateless waits preserve their existing in-attempt handoff.
    /// Retained-provider waits require an exactly confirmed parked-session
    /// graph and atomically create a fresh attempt/generation while refencing
    /// the staged call and step. The completed source attempt and parked
    /// checkpoint remain immutable evidence; an unconfirmed graph stays
    /// unclaimed so maintenance can repair confirmation without replay.
    /// Expired approved rows encountered in the bounded window are atomically
    /// marked expired and audited so they cannot permanently block newer
    /// eligible approvals.
    /// The caller must rehydrate current principal/rules, rebuild the preview,
    /// consume the approval, and execute the ordinary resolver; this claim
    /// authorizes none of those actions.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, malformed approval/tool/run
    /// linkage, an invalid durable lease, lease-time overflow, or persistence
    /// failure.
    pub async fn claim_next_approved(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiApprovedRunClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.claim_approved_once(worker_id.to_owned(), now).await {
                Ok(result) => return Ok(result),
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
        reason = "approved run claims preserve ORM failure classification across a fenced retry"
    )]
    async fn claim_approved_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
    ) -> Result<Option<AiApprovedRunClaim>, TransactionError> {
        let database = self.database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let epoch = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let mut approvals = tx
                        .query::<AiApprovalRecord>()
                        .filter(AiApprovalRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("approved".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limits.maximum_candidate_scan as i64)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    approvals.sort_by_key(|approval| (approval.created_at, approval.id));

                    for approval in approvals {
                        if approval.expires_at <= now.unix_timestamp() {
                            expire_elapsed_approval(tx, approval, &worker_id).await?;
                            continue;
                        }
                        let (call, run, parked_wait) =
                            match validate_approved_handoff(tx, &approval, now).await {
                                Ok(ApprovedHandoff::Proceed {
                                    call,
                                    run,
                                    parked_wait,
                                }) => (*call, *run, parked_wait),
                                Ok(ApprovedHandoff::Skip) => continue,
                                Ok(ApprovedHandoff::Expire(reason)) => {
                                    expire_unclaimable_approval(tx, &approval, &worker_id, reason)
                                        .await?;
                                    continue;
                                }
                                Err(error)
                                    if matches!(
                                        error.code,
                                        OrmErrorCode::InternalError | OrmErrorCode::Conflict
                                    ) =>
                                {
                                    // One malformed approved row must not fail every
                                    // later approved claim. It is expired, so it can
                                    // never be consumed, and audited.
                                    expire_unclaimable_approval(
                                        tx,
                                        &approval,
                                        &worker_id,
                                        "approval_handoff_invalid",
                                    )
                                    .await?;
                                    continue;
                                }
                                Err(error) => return Err(error),
                            };
                        let claim = commit_approved_claim(
                            tx,
                            approval,
                            call,
                            run,
                            parked_wait,
                            epoch,
                            &worker_id,
                            now,
                            limits.lease_ttl,
                        )
                        .await?;
                        return Ok(Some(claim));
                    }
                    Ok(None)
                })
            })
            .await
    }
}
