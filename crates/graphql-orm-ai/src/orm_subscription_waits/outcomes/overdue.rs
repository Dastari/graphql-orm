//! The bounded end of a wait that cannot reach its own timeout.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use crate::orm_runs::{
    MissingToolStepPolicy, append_terminal_run_event_with_step_policy, canonical_second,
    exact_state, retry_transaction,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::waiter_exact_state;
use crate::orm_subscription_waits::types::{
    AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome,
};
use crate::orm_support::{heap_future, map_transaction};
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiSessionRecord, AiSubscriptionWaiterRecord,
    CreateAiAuditEventRecordInput, UpdateAiRunRecordInput, UpdateAiSubscriptionWaiterRecordInput,
};
use crate::{AiError, AiRunState};

/// How long after its own timeout a wait that still fails is kept open.
///
/// Until then every failure that is not a refusal leaves the wait to the next
/// claim, so an outage of this length costs no work. Afterwards the first such
/// failure closes it.
const OVERDUE_GRACE_SECONDS: i64 = 3_600;

/// The code of a wait, run, call and step that closed for being overdue. It
/// does not say what kept the wait from ending.
const REASON: &str = "subscription_wait_overdue";

impl OrmAiSubscriptionWaitService {
    /// Ends a pass that failed without deciding anything about the wait.
    ///
    /// The claim lapses and a later pass tries again, unless the wait is
    /// overdue: then it closes as `subscription_wait_overdue`. A closure that
    /// fails as well changes nothing, and the original error is returned.
    pub(in crate::orm_subscription_waits) async fn leave_to_next_claim(
        &self,
        claim: &AiSubscriptionWaitClaim,
        error: AiError,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        match heap_future(|| {
            self.close_overdue(claim.waiter_id.0, claim.row_version, &claim.worker_id)
        })
        .await
        {
            Ok(true) => Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                waiter_id: claim.waiter_id,
                run_id: claim.run_id,
            }),
            Ok(false) | Err(_) => Err(error),
        }
    }

    /// Closes one open wait that is overdue, and its run, as
    /// `recovery_required`. Returns whether it did.
    ///
    /// `observed_version` fences the closure: it applies only to the exact row
    /// the failed attempt saw. Nothing closes while the run or the session
    /// cannot be read, because neither could be told. A hidden call or step
    /// stays open, and session retention closes it later.
    pub(in crate::orm_subscription_waits) async fn close_overdue(
        &self,
        waiter_id: Uuid,
        observed_version: i64,
        worker_id: &str,
    ) -> Result<bool, AiError> {
        let now = canonical_second(self.clock.now());
        let now_unix = now.unix_timestamp();
        let closed = retry_transaction(self.limits.maximum_transaction_retries, || {
            let worker_id = worker_id.to_owned();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(waiter) = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(false);
                        };
                        if waiter.row_version != observed_version
                            || !matches!(waiter.state.as_str(), "waiting" | "claimed")
                            || now_unix.saturating_sub(waiter.expires_at) < OVERDUE_GRACE_SECONDS
                        {
                            return Ok(false);
                        }
                        let Some(run) = tx
                            .find_by_id::<AiRunRecord>(&waiter.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(false);
                        };
                        if tx
                            .find_by_id::<AiSessionRecord>(&waiter.session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .is_none()
                            || run.session_id != waiter.session_id
                            || run.state != AiRunState::WaitingSubscription.as_str()
                            || run.attempt_id.is_some()
                            || run.lease_owner.is_some()
                        {
                            return Ok(false);
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("recovery_required".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                                    next_attempt_at: Some(None),
                                    error_code: Some(Some(REASON.to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        // Also closes the waiting call and its step.
                        heap_future(|| {
                            append_terminal_run_event_with_step_policy(
                                tx,
                                &run,
                                AiRunState::RecoveryRequired,
                                Some(REASON),
                                now,
                                MissingToolStepPolicy::SkipAndAudit {
                                    actor_principal_kind: "ai_worker",
                                    actor_subject: &worker_id,
                                    action: "ai.subscription_wait.overdue_step_missing",
                                    reason_code: "overdue_tool_step_missing",
                                },
                                false,
                            )
                        })
                        .await?;
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: "ai_worker".to_owned(),
                            actor_subject: worker_id,
                            action: "ai.subscription_wait.overdue_closed".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: waiter.id.to_string(),
                            outcome: "recovery_required".to_owned(),
                            reason_code: REASON.to_owned(),
                            correlation_id: waiter.run_id.to_string(),
                            causation_id: Some(waiter.id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(true)
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        if closed {
            tracing::warn!(
                waiter_id = %waiter_id,
                code = REASON,
                "AI subscription wait did not end within the time allowed after its timeout and was closed"
            );
        }
        Ok(closed)
    }
}
