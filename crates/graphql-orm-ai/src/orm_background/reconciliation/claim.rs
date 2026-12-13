use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    claim_from_records, exact_background_state, load_background_claim_graph, submission_invalid,
    validate_active_reconciliation_record, validate_claimable_submission,
};
use super::super::receipts::match_background_receipt;
use super::super::types::{AiOpenAiBackgroundReconciliationClaim, BackgroundSubmissionState};
use super::defect::PassFailures;
use super::queue::{QueueCandidate, QueuePass};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_runs::{canonical_second, retry_transaction, validate_worker_id};
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Claims the longest-due eligible submission, or reclaims one whose
    /// reconciliation lease expired.
    ///
    /// Each candidate has its own state-machine transaction. It revalidates
    /// the exact submission, run, session, original attempt, uncertain budget,
    /// and original egress allow before it CAS-increments the reconciliation
    /// generation. A verified webhook is not required and grants no priority
    /// or authority at this boundary.
    ///
    /// A candidate with a stored defect is never claimed. It is postponed by
    /// `maximum_retry_delay`, audited once for the defect, and the pass goes
    /// on with the next candidate. A candidate that was refused for another
    /// reason, for example because a row policy hides its session, is not
    /// postponed: it only moves behind the others. A closed runtime epoch, a
    /// lost database or lasting contention ends the pass, and so do a few such
    /// refusals in a row. The next pass then goes on behind them.
    ///
    /// A submission whose session was archived or deleted is not claimed
    /// either. It is postponed and audited with its own reason, and is no error.
    ///
    /// The returned claim still grants no provider retrieval authority. The
    /// future retrieval service must rehydrate current authority and audit a
    /// new exact egress allow before any provider request.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, a closed runtime epoch, time
    /// overflow, persistence failure, or when the pass could not handle one or
    /// more submissions and claimed none.
    pub async fn claim_next(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiOpenAiBackgroundReconciliationClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let scanned_at = canonical_second(self.clock.now());
        let queue = self
            .load_queue(QueuePass::Claim, scanned_at.unix_timestamp())
            .await?;
        let mut failures = PassFailures::default();
        for candidate in queue {
            // Read again for each candidate: a long pass must not grant a lease
            // that has partly run out, or claim past a deadline.
            let now = canonical_second(self.clock.now());
            let claimed = retry_transaction(self.limits.maximum_transaction_retries, || {
                self.claim_candidate_once(worker_id.to_owned(), candidate, now)
            })
            .await;
            match claimed {
                Ok(Some(claim)) => {
                    failures.warn_of_refusals();
                    return Ok(Some(claim));
                }
                Ok(None) => failures.candidate_passed(),
                Err(error) => {
                    self.set_aside(
                        QueuePass::Claim,
                        candidate,
                        worker_id,
                        now,
                        error,
                        &mut failures,
                    )
                    .await?;
                }
            }
            if failures.end_pass() {
                break;
            }
        }
        failures.warn_of_refusals();
        failures.into_error().map_or(Ok(None), Err)
    }

    /// Claims `candidate`, or returns `None` if it changed since the scan.
    #[allow(
        clippy::result_large_err,
        reason = "background claim retries use the ORM transaction failure to distinguish contention from rejection"
    )]
    pub(super) async fn claim_candidate_once(
        &self,
        worker_id: String,
        candidate: QueueCandidate,
        now: OffsetDateTime,
    ) -> Result<Option<AiOpenAiBackgroundReconciliationClaim>, TransactionError> {
        let database = self.worker_database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let Some(current) = candidate
                        .reload(tx, QueuePass::Claim, now.unix_timestamp())
                        .await?
                    else {
                        return Ok(None);
                    };
                    validate_claimable_submission(&current, now, limits.maximum_retries)?;
                    let graph = load_background_claim_graph(tx, &current).await?;
                    let generation = current
                        .reconciliation_generation
                        .checked_add(1)
                        .ok_or_else(submission_invalid)?;
                    let configured_expiry = now
                        .checked_add(limits.lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                        .unix_timestamp();
                    let deadline = current
                        .reconciliation_deadline
                        .ok_or_else(submission_invalid)?;
                    let expiry = configured_expiry.min(deadline);
                    if expiry <= now.unix_timestamp() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let previous_state = BackgroundSubmissionState::from_persisted(&current.state)
                        .ok_or_else(submission_invalid)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            exact_background_state(&current.state),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                state: Some(
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ),
                                reconciliation_owner: Some(Some(worker_id.clone())),
                                reconciliation_generation: Some(generation),
                                reconciliation_lease_expires_at: Some(Some(expiry)),
                                reconciliation_next_attempt_at: Some(Some(expiry)),
                                retrieval_egress_decision_id: Some(None),
                                // Every check passed, so an earlier defect is
                                // gone and a later one is audited again.
                                reconciliation_examine_after: Some(0),
                                reconciliation_failure_kinds: Some(0),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                        return Ok(None);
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
                        .map_err(|_| submission_invalid())
                })
            })
            .await
    }
}
