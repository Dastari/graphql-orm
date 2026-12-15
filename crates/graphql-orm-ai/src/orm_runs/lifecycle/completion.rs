//! Fenced terminal completion and retry scheduling.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::{Duration, OffsetDateTime};

use crate::orm_runs::fencing::{persisted_state, valid_safe_code};
use crate::orm_runs::{
    AiRunCompletion, AiRunLease, MissingToolStepPolicy, OrmAiRunService, append_attempt_outcome,
    append_terminal_run_event_with_step_policy, canonical_second, close_abandoned_run_work,
    exact_state, load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::{heap_future, map_transaction};
use crate::persistence::{AiRunRecord, UpdateAiRunRecordInput};
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    /// Completes a current attempt and appends its immutable outcome in the
    /// same fenced transaction.
    ///
    /// Budget usage must be reconciled before a successful/failed terminal
    /// completion. Ambiguous provider execution must use `RecoveryRequired`.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired/stale fence, invalid transition, duplicate
    /// outcome, or persistence failure.
    pub async fn finish(
        &self,
        lease: &AiRunLease,
        completion: AiRunCompletion,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        // Decides whether the terminal event may offer a retry from what the
        // tool calls and budget reservations of the run show.
        let filtering_excluded = if matches!(
            completion.final_state,
            AiRunState::Cancelled | AiRunState::Failed | AiRunState::RecoveryRequired
        ) {
            crate::orm_runs::recovery_filtering_excluded(&self.database).await
        } else {
            false
        };
        retry_transaction(self.limits.maximum_transaction_retries, || {
            self.finish_once_with_filtering(
                lease.clone(),
                completion.clone(),
                now,
                filtering_excluded,
            )
        })
        .await
        .map_err(map_transaction)
    }

    /// One attempt of [`Self::finish`]. Every attempt re-validates the exact
    /// lease fence, so a retry after an attempt that committed but whose
    /// acknowledgement was lost finds the run already closed and is refused
    /// with `Conflict` instead of writing a second outcome.
    #[cfg(all(test, feature = "sqlite"))]
    #[allow(
        clippy::result_large_err,
        reason = "the completion future passes the original ORM transaction failure to the fenced retry helper"
    )]
    pub(in crate::orm_runs) fn finish_once(
        &self,
        lease: AiRunLease,
        completion: AiRunCompletion,
        now: OffsetDateTime,
    ) -> impl std::future::Future<Output = Result<(), TransactionError>> + '_ {
        self.finish_once_with_filtering(lease, completion, now, false)
    }

    #[allow(
        clippy::result_large_err,
        reason = "the completion future passes the original ORM transaction failure to the fenced retry helper"
    )]
    fn finish_once_with_filtering(
        &self,
        lease: AiRunLease,
        completion: AiRunCompletion,
        now: OffsetDateTime,
        filtering_excluded: bool,
    ) -> impl std::future::Future<Output = Result<(), TransactionError>> + '_ {
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    let current_state = persisted_state(&current)?;
                    if !current_state.can_transition_to(completion.final_state) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(&current.state),
                            UpdateAiRunRecordInput {
                                recovery_examined_at: (current.recovery_examined_at != 0)
                                    .then_some(0),
                                state: Some(completion.final_state.as_str().to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                lease_heartbeat_at: Some(None),
                                next_attempt_at: Some(None),
                                error_code: Some(completion.error_code.clone()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    // The event must classify from the value that lands on the
                    // run row, because that is what the retry mutation will
                    // later re-evaluate. Classifying from `outcome_code` would
                    // let a completion with an outcome code but no error code
                    // advertise a retry the mutation then refuses.
                    let terminal_error_code = completion.error_code.clone();
                    append_attempt_outcome(
                        tx,
                        &lease,
                        completion.final_state,
                        completion.outcome_code,
                        completion.provider_response_id,
                        now,
                    )
                    .await?;
                    append_terminal_run_event_with_step_policy(
                        tx,
                        &current,
                        completion.final_state,
                        terminal_error_code.as_deref(),
                        now,
                        MissingToolStepPolicy::SkipAndAudit {
                            actor_principal_kind: "ai_worker",
                            actor_subject: &lease.worker_id,
                            action: "ai.run.finish.tool_step_missing",
                            reason_code: "finish_tool_step_missing",
                        },
                        filtering_excluded,
                    )
                    .await
                })
            })
    }

    /// Schedules a bounded retry and relinquishes the current fence.
    ///
    /// The same transaction closes what only this attempt could still use. An
    /// open tool call and its step become `recovery_required` with
    /// `error_code`, which says that the outcome is unknown. Unused approvals
    /// expire, an action that a native provider only prepared is abandoned, a
    /// parked provider session goes to cleanup, and a wait whose outcome was not
    /// consumed closes. Budget reservations and provider-session claims of the
    /// attempt keep their own expiry. A step that cannot be read is recorded in
    /// the audit log and left to session retention.
    ///
    /// The next attempt starts with a new provider turn and may request the
    /// same tool again. Finish the run as [`AiRunState::RecoveryRequired`]
    /// instead when an open call may have changed something.
    ///
    /// # Errors
    ///
    /// Fails for an invalid delay/code, exhausted retry ceiling, an expired or
    /// stale fence, an invalid transition, or persistence failure.
    pub async fn schedule_retry(
        &self,
        lease: &AiRunLease,
        delay: Duration,
        error_code: impl Into<String>,
    ) -> Result<(), AiError> {
        let error_code = error_code.into();
        if delay.is_negative()
            || delay > self.limits.maximum_retry_delay
            || !valid_safe_code(&error_code)
        {
            return Err(AiError::InvalidInput(
                "invalid redacted run retry".to_owned(),
            ));
        }
        if lease.retry_count >= self.limits.maximum_run_retries {
            return Err(AiError::Conflict);
        }
        let now = canonical_second(self.clock.now());
        let eligible_at = now
            .checked_add(delay)
            .ok_or_else(|| AiError::InvalidConfiguration("run retry time overflow".to_owned()))?;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let error_code = error_code.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        let current_state = persisted_state(&current)?;
                        if !current_state.can_transition_to(AiRunState::RetryScheduled)
                            || current.retry_count < 0
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let retry_count = current
                            .retry_count
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let outcome = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(&current.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::RetryScheduled.as_str().to_owned()),
                                    attempt_id: Some(None),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    retry_count: Some(retry_count),
                                    next_attempt_at: Some(Some(eligible_at.unix_timestamp())),
                                    error_code: Some(Some(error_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        heap_future(|| {
                            close_abandoned_run_work(
                                tx,
                                &current,
                                &error_code,
                                now.unix_timestamp(),
                                MissingToolStepPolicy::SkipAndAudit {
                                    actor_principal_kind: "ai_worker",
                                    actor_subject: &lease.worker_id,
                                    action: "ai.run.retry.tool_step_missing",
                                    reason_code: "retry_tool_step_missing",
                                },
                            )
                        })
                        .await?;
                        append_attempt_outcome(
                            tx,
                            &lease,
                            AiRunState::RetryScheduled,
                            error_code,
                            None,
                            now,
                        )
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
