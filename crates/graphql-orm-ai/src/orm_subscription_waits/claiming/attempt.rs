//! One candidate claim transaction.

use std::sync::{Arc, Mutex};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::missing_linked_row;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::waiter_exact_state;
use crate::orm_subscription_waits::types::AiSubscriptionWaitClaim;
use crate::persistence::{
    AiRunRecord, AiSessionRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput, AiSubscriptionWaiterRecord, AiToolCallRecord,
    UpdateAiSubscriptionWaiterRecordInput,
};
use crate::{AiRunState, AiSubscriptionWaiterId};

use super::quarantine::quarantine_waiter_candidate;

pub(super) struct WaiterClaimAttemptState {
    pub(super) observed_version: i64,
    pub(super) observed_state: String,
    pub(super) attempted_quarantine: bool,
}

impl OrmAiSubscriptionWaitService {
    /// Validates one waiter, and claims or quarantines it.
    ///
    /// A linked row that is not found quarantines the waiter only when
    /// `missing_row_is_defect`. Otherwise a policy may be hiding the row, so
    /// the attempt fails and changes nothing.
    #[allow(
        clippy::result_large_err,
        reason = "per-candidate claiming preserves the original ORM failure for retry classification"
    )]
    pub(super) async fn claim_candidate_once(
        &self,
        worker_id: String,
        waiter_id: Uuid,
        now: OffsetDateTime,
        claim_expires_at: OffsetDateTime,
        attempt_state: Arc<Mutex<WaiterClaimAttemptState>>,
        missing_row_is_defect: bool,
    ) -> Result<Option<AiSubscriptionWaitClaim>, TransactionError> {
        let now_unix = now.unix_timestamp();
        self.custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let Some(waiter) = tx
                        .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(None);
                    };
                    if !matches!(waiter.state.as_str(), "waiting" | "claimed") {
                        return Ok(None);
                    }
                    if waiter.state == "claimed"
                        && waiter
                            .claim_expires_at
                            .is_some_and(|expires| expires > now_unix)
                    {
                        return Ok(None);
                    }
                    {
                        let mut state = attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.observed_version = waiter.row_version;
                        state.observed_state = waiter.state.clone();
                        state.attempted_quarantine = false;
                    }
                    if waiter.events_examined < 0
                        || waiter.maximum_events <= 0
                        || waiter.events_examined > waiter.maximum_events
                        || waiter.claim_generation < 0
                        || waiter.claim_generation == i64::MAX
                        || waiter.protected_request.is_none()
                        || waiter.protected_cursor.is_none()
                    {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                None,
                                None,
                                missing_row_is_defect,
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    }
                    let Some(run) = tx
                        .find_by_id::<AiRunRecord>(&waiter.run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        if !missing_row_is_defect {
                            return Err(missing_linked_row(false));
                        }
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                None,
                                None,
                                missing_row_is_defect,
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let Some(session) = tx
                        .find_by_id::<AiSessionRecord>(&waiter.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        if !missing_row_is_defect {
                            return Err(missing_linked_row(false));
                        }
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                None,
                                missing_row_is_defect,
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let Some(call) = tx
                        .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        if !missing_row_is_defect {
                            return Err(missing_linked_row(false));
                        }
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                None,
                                missing_row_is_defect,
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let adoptions = tx
                        .query::<AiSubscriptionWaitAdoptionRecord>()
                        .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                            waiter_id: Some(UuidFilter {
                                eq: Some(waiter.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if run.session_id != waiter.session_id
                        || run.state != AiRunState::WaitingSubscription.as_str()
                        || run.attempt_id.is_some()
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                        || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
                        || session.id != waiter.session_id
                        || session.state != "active"
                        || session.deleted_at.is_some()
                        || session.owner_principal_kind != waiter.owner_principal_kind
                        || session.owner_subject != waiter.owner_subject
                        || call.run_id != waiter.run_id
                        || call.state != "waiting_subscription"
                        || call.completed_at.is_some()
                        || !adoptions.is_empty()
                    {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                Some(&call),
                                missing_row_is_defect,
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    }
                    let generation = waiter
                        .claim_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let updated = tx
                        .compare_and_swap::<AiSubscriptionWaiterRecord>(
                            &waiter.id,
                            waiter.row_version,
                            waiter_exact_state(&waiter.state),
                            UpdateAiSubscriptionWaiterRecordInput {
                                state: Some("claimed".to_owned()),
                                claim_owner: Some(Some(worker_id.clone())),
                                claim_generation: Some(generation),
                                claim_expires_at: Some(Some(claim_expires_at.unix_timestamp())),
                                // The failure episode ends here. Leave nothing
                                // behind that a later one could mistake for its
                                // own audits.
                                claim_failure_kinds: Some(0),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let ConditionalUpdateOutcome::Updated(updated) = updated {
                        return Ok(Some(AiSubscriptionWaitClaim {
                            waiter_id: AiSubscriptionWaiterId(updated.id),
                            run_id: crate::AiRunId(updated.run_id),
                            claim_generation: updated.claim_generation,
                            claim_expires_at,
                            row_version: updated.row_version,
                            worker_id,
                        }));
                    }
                    Ok(None)
                })
            })
            .await
    }
}
