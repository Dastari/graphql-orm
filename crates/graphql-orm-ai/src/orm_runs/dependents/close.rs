//! Closure of rows that depend on a settled run.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::expire_open_approvals_of_run;
use crate::persistence::{AiAuditEventRecord, AiRunRecord, CreateAiAuditEventRecordInput};
use crate::{AiOrmBackend, AiRunState};

use super::waits::close_open_wait_of_run;
use super::{
    MissingToolStepPolicy, abandon_native_approval_candidates, close_open_tool_calls_of_run,
};

/// Closes everything that only a live run may still use, in the caller's
/// transaction: every unconsumed approval, and a provider session parked on
/// the run's wait.
///
/// Cancellation calls this directly after closing its active tool calls. Every
/// other closing transition calls [`close_run_dependents_with_calls`].
pub(crate) async fn close_run_dependents(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    expire_open_approvals_of_run(tx, run.id).await?;
    crate::orm_support::heap_future(|| close_parked_provider_session_of_run(tx, run)).await
}

/// Closes every dependent row of a settled run: unconsumed approvals, parked
/// provider sessions, and (unless the run completed) any still-open tool calls
/// and their steps as `recovery_required`.
pub(crate) async fn close_run_dependents_with_calls(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    final_state: AiRunState,
    outcome_code: Option<&str>,
    now: i64,
    missing_row_is_defect: bool,
) -> Result<(), OrmPublicError> {
    close_run_dependents(tx, run).await?;
    if final_state != AiRunState::Completed {
        let reason = outcome_code.unwrap_or("run_closed_recovery_required");
        close_open_tool_calls_of_run(
            tx,
            run.id,
            reason,
            now,
            MissingToolStepPolicy::from_filtering_excluded(missing_row_is_defect),
        )
        .await?;
    }
    Ok(())
}

/// Closes everything that an attempt leaves open when it gives up its lease for
/// a retry, in the caller's transaction: an action that a native provider only
/// prepared, unconsumed approvals, a parked provider session, the run's wait,
/// and open tool calls with their steps.
///
/// The caller must give up the lease in the same transaction. A call that may
/// have run is recorded as `recovery_required`, see
/// [`close_open_tool_calls_of_run`].
pub(crate) async fn close_abandoned_run_work(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    reason_code: &str,
    now: i64,
    missing_step_policy: MissingToolStepPolicy<'_>,
) -> Result<(), OrmPublicError> {
    // A prepared action needs an approval before it can run, so it never ran.
    abandon_native_approval_candidates(tx, run.id, AiRunState::RetryScheduled, now).await?;
    close_run_dependents(tx, run).await?;
    close_open_wait_of_run(tx, run.id, now).await?;
    close_open_tool_calls_of_run(tx, run.id, reason_code, now, missing_step_policy).await
}

/// Moves a provider session parked on `run`'s wait to exact-reference cleanup
/// because the run closed.
///
/// Without this, cleanup could learn that the run closed only by reading the
/// run of every parked binding, which no bounded SQL predicate can express.
/// The binding now reaches the ordinary `cleanup_required` scan bucket in the
/// same transaction that closes the run.
async fn close_parked_provider_session_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    const REASON: &str = "provider_session_parked_wait_closed";
    let bindings = crate::orm_support::heap_future(|| {
        tx.query::<AiProviderSessionBindingRecord>()
            .filter(
                crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(run.session_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .internal_limit(2)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    for binding in bindings {
        if binding.state != crate::AiProviderSessionState::ParkedWait.as_str()
            || binding.claimed_run_id != Some(run.id)
        {
            continue;
        }
        let outcome = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiProviderSessionBindingRecord>(
                &binding.id,
                binding.row_version,
                crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some(
                            crate::AiProviderSessionState::ParkedWait
                                .as_str()
                                .to_owned(),
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                crate::orm_provider_session::UpdateAiProviderSessionBindingRecordInput {
                    state: Some(
                        crate::AiProviderSessionState::CleanupRequired
                            .as_str()
                            .to_owned(),
                    ),
                    last_run_id: Some(Some(run.id)),
                    claimed_run_id: Some(None),
                    claimed_attempt_id: Some(None),
                    claimed_run_lease_generation: Some(None),
                    claim_owner: Some(None),
                    claim_expires_at: Some(None),
                    cleanup_owner: Some(None),
                    cleanup_lease_expires_at: Some(None),
                    cleanup_next_attempt_at: Some(Some(0)),
                    cleanup_reason_code: Some(Some(REASON.to_owned())),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        crate::orm_support::heap_future(|| {
            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                actor_principal_kind: "system".to_owned(),
                actor_subject: "provider-session-lifecycle".to_owned(),
                action: "ai.provider_session.cleanup_required".to_owned(),
                resource_kind: "ai_provider_session".to_owned(),
                resource_reference: binding.id.to_string(),
                outcome: "allowed".to_owned(),
                reason_code: REASON.to_owned(),
                correlation_id: binding.id.to_string(),
                causation_id: Some(run.id.to_string()),
                policy_version: None,
            })
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    Ok(())
}
