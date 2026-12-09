//! Single-candidate atomic run claiming, quarantine, and delegated-claim refusal.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, TransactionError, TransactionMode,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::dependents::quarantine_unclaimable_run;
use super::super::events::{append_attempt_outcome, append_terminal_run_event};
use super::super::fencing::{canonical_second, exact_state, lease_from_record};
use super::super::types::{AiRunLease, OrmAiRunService};
use crate::persistence::*;
use crate::{AiError, AiOrmBackend, AiRunState};

impl OrmAiRunService {
    #[allow(
        clippy::result_large_err,
        reason = "run claiming separates business outcomes from the ORM failure that drives transaction retries"
    )]
    pub(super) async fn claim_once(
        &self,
        worker_id: String,
        run_id: Uuid,
    ) -> Result<Result<Option<AiRunLease>, AiError>, TransactionError> {
        let database = self.database.clone();
        let limits = self.limits;
        let clock = self.clock.clone();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let now = canonical_second(clock.now());
                    let epoch = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let expiry = match now.checked_add(limits.lease_ttl) {
                        Some(expiry) => expiry,
                        None => return Ok(Err(AiError::PersistenceFailed)),
                    };
                    let candidates = tx
                        .find_by_id::<AiRunRecord>(&run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .into_iter()
                        .filter(|run| {
                            matches!(run.state.as_str(), "queued" | "retry_scheduled")
                                && run
                                    .next_attempt_at
                                    .is_none_or(|at| at <= now.unix_timestamp())
                        })
                        .collect::<Vec<_>>();
                    for current in candidates {
                        let generation = current.lease_generation.checked_add(1).filter(|_| {
                            current.lease_generation >= 0
                                && current.retry_count >= 0
                                && current.attempt_id.is_none()
                                && current.lease_owner.is_none()
                                && current.lease_expires_at.is_none()
                                && (current.error_code.as_deref()
                                    != Some("checkpoint_adoption_ready")
                                    || current.latest_checkpoint_id.is_some())
                        });
                        let reference = serde_json::from_value::<PrincipalReference>(
                            current.principal_reference.clone(),
                        );
                        let (Some(generation), Ok(reference)) = (generation, reference) else {
                            // One malformed queued row must not block every
                            // other run. Close it without a lease or attempt;
                            // it is never replayed.
                            quarantine_unclaimable_run(
                                tx,
                                &current,
                                &worker_id,
                                now.unix_timestamp(),
                            )
                            .await?;
                            continue;
                        };
                        let delegated =
                            crate::principal_projection::is_delegated_reference(&reference);
                        let attempt = tx
                            .insert::<AiRunAttemptRecord>(CreateAiRunAttemptRecordInput {
                                run_id: current.id,
                                lease_generation: generation,
                                worker_id: worker_id.clone(),
                                claimed_at: now.unix_timestamp(),
                                finished_at: None,
                                provider_response_id: None,
                                outcome_code: None,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                        let outcome = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(&current.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::Leased.as_str().to_owned()),
                                    attempt_id: Some(Some(attempt.id)),
                                    lease_owner: Some(Some(worker_id.clone())),
                                    recovery_epoch_id: Some(Some(epoch)),
                                    lease_generation: Some(generation),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    next_attempt_at: Some(None),
                                    error_code: Some(None),
                                    latest_checkpoint_id: Some(
                                        (current.error_code.as_deref()
                                            == Some("checkpoint_adoption_ready"))
                                        .then_some(current.latest_checkpoint_id)
                                        .flatten(),
                                    ),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated = match outcome {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        let lease = match lease_from_record(&updated) {
                            Ok(lease) => lease,
                            Err(_) => return Ok(Err(AiError::PersistenceFailed)),
                        };
                        if !delegated {
                            return Ok(Ok(Some(lease)));
                        }
                        refuse_delegated_claim(tx, &updated, &lease, now).await?;
                    }
                    Ok(Ok(None))
                })
            })
            .await
    }
}

/// Closes a freshly leased run whose stored principal reference is delegated
/// or sessionless, in the claim transaction that leased it.
///
/// Releases before 0.130.0 could queue such a run. Its worker would resolve
/// the reference to the user session behind it and act with the full user's
/// authority, so the run never reaches a worker: the lease is finished as
/// `Failed` with [`crate::principal_projection::DELEGATED_REFERENCE_CODE`],
/// which retry admission refuses, exactly as an ordinary fenced completion
/// would record it. Nothing is resolved, decrypted, or sent anywhere.
async fn refuse_delegated_claim(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    leased: &AiRunRecord,
    lease: &AiRunLease,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
    let outcome = tx
        .compare_and_swap::<AiRunRecord>(
            &leased.id,
            leased.row_version,
            exact_state(AiRunState::Leased.as_str()),
            UpdateAiRunRecordInput {
                recovery_examined_at: (leased.recovery_examined_at != 0).then_some(0),
                state: Some(AiRunState::Failed.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(code.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    append_attempt_outcome(tx, lease, AiRunState::Failed, code.to_owned(), None, now).await?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: lease.worker_id().to_owned(),
        action: "ai.run.principal_refused".to_owned(),
        resource_kind: "ai_run".to_owned(),
        resource_reference: leased.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: code.to_owned(),
        correlation_id: leased.id.to_string(),
        causation_id: leased.attempt_id.map(|attempt_id| attempt_id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_terminal_run_event(tx, leased, AiRunState::Failed, Some(code), now).await
}
