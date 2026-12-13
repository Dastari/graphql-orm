//! What a pass does with a submission it could not claim or close.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    exact_background_state, is_submission_invalid, is_submission_link_missing,
    is_submission_session_ended,
};
use super::queue::{QueueCandidate, QueuePass};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_runs::retry_transaction;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};

/// How many refusals in a row end a pass. A failure that lasts, for example of
/// one table, refuses every submission, and each refusal costs up to two
/// transactions and one write.
pub(super) const MAXIMUM_CONSECUTIVE_REFUSALS: usize = 3;

/// Logged instead of an error code for a bound row that a read did not return.
const BOUND_ROW_NOT_READ: &str = "BOUND_ROW_NOT_READ";

/// Why a submission is postponed and audited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PostponeReason {
    /// A stored defect that a claim found.
    ClaimInvalid,
    /// A stored defect that a close after the deadline found.
    ExpiryInvalid,
    /// Nothing is wrong, but the session was archived or deleted.
    SessionEnded,
}

impl PostponeReason {
    const fn defect(pass: QueuePass) -> Self {
        match pass {
            QueuePass::Claim => Self::ClaimInvalid,
            QueuePass::Expiry => Self::ExpiryInvalid,
        }
    }

    /// Persisted in `reconciliation_failure_kinds`: never reuse a bit.
    const fn bit(self) -> i64 {
        match self {
            Self::ClaimInvalid => 1 << 0,
            Self::ExpiryInvalid => 1 << 1,
            Self::SessionEnded => 1 << 2,
        }
    }

    const fn code(self) -> &'static str {
        match self {
            Self::ClaimInvalid => "background_submission_claim_invalid",
            Self::ExpiryInvalid => "background_submission_expiry_invalid",
            Self::SessionEnded => "background_submission_session_ended",
        }
    }
}

/// The first failures of one pass, and what it learned about them.
#[derive(Debug, Default)]
pub(super) struct PassFailures {
    refusal: Option<AiError>,
    defect: Option<AiError>,
    refusals: usize,
    /// Refusals in a row whose submission was moved back. Any other result
    /// starts over, except a refusal whose submission was not moved.
    consecutive_refusals: usize,
    /// Safe code of the first refusal that was not a missing row.
    refusal_code: Option<&'static str>,
    /// Whether a row that was not found certainly does not exist. Decided for
    /// the first missing row of the pass and kept for the rest.
    filtering_excluded: Option<bool>,
}

impl PassFailures {
    /// Whether a candidate failed for a reason that is not its own defect.
    pub(super) const fn refused(&self) -> bool {
        self.refusal.is_some()
    }

    /// Notes a candidate for which every statement worked: the refusals before
    /// it did not concern all submissions.
    pub(super) const fn candidate_passed(&mut self) {
        self.consecutive_refusals = 0;
    }

    /// Whether so many submissions in a row were refused that the next one
    /// probably will be too. Each of them moved behind the others, so the next
    /// pass starts with those that this one did not reach.
    pub(super) const fn end_pass(&self) -> bool {
        self.consecutive_refusals >= MAXIMUM_CONSECUTIVE_REFUSALS
    }

    /// Notes a refusal that the database or a policy reported as `error`.
    pub(super) fn refuse(&mut self, error: TransactionError) {
        self.refusals += 1;
        self.note_cause(error);
    }

    /// Keeps the first code and error of the pass, without counting another
    /// refused submission.
    fn note_cause(&mut self, error: TransactionError) {
        self.refusal_code
            .get_or_insert(error.public_error().code.as_str());
        self.refusal.get_or_insert(map_transaction(error));
    }

    /// Notes a bound row that was not found. Perhaps it is only hidden, so the
    /// error does not report it as absent.
    pub(super) fn refuse_missing_row(&mut self) {
        self.refusals += 1;
        self.refusal.get_or_insert(AiError::PersistenceFailed);
    }

    /// The failure to report. A refusal goes first: no audit row records it.
    pub(super) fn into_error(self) -> Option<AiError> {
        self.refusal.or(self.defect)
    }

    /// The safe error code and the number of refusals to log, if there were any.
    pub(super) fn refusal_summary(&self) -> Option<(&'static str, usize)> {
        self.refused().then(|| {
            (
                self.refusal_code.unwrap_or(BOUND_ROW_NOT_READ),
                self.refusals,
            )
        })
    }

    /// Writes one warning for all refusals of the pass, if there were any. It
    /// names the first error code, which the result of the pass does not.
    pub(super) fn warn_of_refusals(&self) {
        if let Some((error_code, refusals)) = self.refusal_summary() {
            tracing::warn!(
                code = "background_submission_refused",
                error_code,
                refusals,
                "AI background reconciliation passed over a submission it could not handle"
            );
        }
    }
}

/// Whether `error` concerns every candidate: a closed epoch, lasting
/// contention, or a transaction the database could not run. An error that a
/// statement returned inside the transaction is not among them, because the
/// ORM reports a row that cannot be decoded in the same way. If the database
/// is gone, the next transaction shows it.
fn ends_pass(error: &TransactionError) -> bool {
    !matches!(error, TransactionError::Rejected(_))
        || crate::orm_runtime_recovery::is_epoch_not_live(error.public_error())
}

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Moves a candidate that failed with `error` out of the way of the others
    /// and records the failure, so that the pass can go on. A stored defect or an
    /// ended session postpones it; anything else only moves it behind the others.
    ///
    /// # Errors
    ///
    /// Returns an error that must end the pass.
    pub(super) async fn set_aside(
        &self,
        pass: QueuePass,
        candidate: QueueCandidate,
        actor: &str,
        now: OffsetDateTime,
        error: TransactionError,
        failures: &mut PassFailures,
    ) -> Result<(), AiError> {
        if ends_pass(&error) {
            return Err(map_transaction(error));
        }
        let link_missing = is_submission_link_missing(error.public_error());
        let postpone = if is_submission_session_ended(error.public_error()) {
            Some(PostponeReason::SessionEnded)
        } else if is_submission_invalid(error.public_error())
            || (link_missing
                && match failures.filtering_excluded {
                    Some(excluded) => excluded,
                    None => *failures
                        .filtering_excluded
                        .insert(self.filtering_excluded().await),
                })
        {
            failures.defect.get_or_insert(map_transaction(error));
            Some(PostponeReason::defect(pass))
        } else {
            if link_missing {
                failures.refuse_missing_row();
            } else {
                failures.refuse(error);
            }
            None
        };
        let moved = match postpone {
            Some(reason) => self
                .postpone_submission(pass, reason, candidate, actor, now)
                .await
                .map(|()| true),
            None => self.rotate_refused_submission(pass, candidate, now).await,
        };
        match moved {
            // A row that was not found does not count: the statements worked.
            Ok(_) if postpone.is_some() || link_missing => failures.candidate_passed(),
            Ok(true) => failures.consecutive_refusals += 1,
            Err(error) if ends_pass(&error) => return Err(map_transaction(error)),
            // The submission keeps its place. That must not stop the others, so
            // it does not count towards the end of the pass: the next one would
            // meet the same submissions first again.
            Ok(false) => {}
            // The refusal of this submission is counted already.
            Err(error) if postpone.is_none() => failures.note_cause(error),
            Err(error) => failures.refuse(error),
        }
        Ok(())
    }

    /// Moves a submission behind the others without a delay: `now` is the last
    /// place among those that are due for another check, and it is due at once.
    /// Nothing proves that the cause is this submission, so nothing is audited
    /// and no defect is recorded. Without this, the refused submissions that
    /// are due longest would fill the window of every pass.
    ///
    /// Returns whether it moved the submission. It does not if the submission
    /// changed since the scan, or already has this place because another pass
    /// moved it within the same second.
    #[allow(
        clippy::result_large_err,
        reason = "the caller tells a refused write from one that must end the pass"
    )]
    async fn rotate_refused_submission(
        &self,
        pass: QueuePass,
        candidate: QueueCandidate,
        now: OffsetDateTime,
    ) -> Result<bool, TransactionError> {
        let now = now.unix_timestamp();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            self.worker_database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(current) = candidate.reload(tx, pass, now).await? else {
                            return Ok(false);
                        };
                        if current.reconciliation_examine_after == now {
                            return Ok(false);
                        }
                        // A lost race needs no second try: the row changed.
                        let moved = tx
                            .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                                &current.id,
                                current.row_version,
                                exact_background_state(&current.state),
                                UpdateAiProviderBackgroundSubmissionRecordInput {
                                    reconciliation_examine_after: Some(now),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        Ok(matches!(moved, ConditionalUpdateOutcome::Updated(_)))
                    })
                })
        })
        .await
    }

    /// Leaves a submission alone for `maximum_retry_delay` because of `reason`,
    /// so that the passes until then reach the submissions behind it.
    ///
    /// Nothing else on the row changes: not its state, lease, due time or
    /// deadline, which validation reads. The submission is neither claimed nor
    /// closed, and is checked in full again afterwards. A failed claim never
    /// postpones past the deadline, where expiry takes over.
    ///
    /// The first failure for each [`PostponeReason`] since the last claim writes
    /// one audit row and one log entry, a warning unless the session only ended.
    /// The reasons already audited are stored on the
    /// submission by the same compare-and-swap, so that bound holds across
    /// passes, workers and restarts. A submission that changed since the scan
    /// is left as it is.
    #[allow(
        clippy::result_large_err,
        reason = "the caller tells a refused write from one that must end the pass"
    )]
    pub(super) async fn postpone_submission(
        &self,
        pass: QueuePass,
        reason: PostponeReason,
        candidate: QueueCandidate,
        actor: &str,
        now: OffsetDateTime,
    ) -> Result<(), TransactionError> {
        let now = now.unix_timestamp();
        let retry_at = now.saturating_add(self.limits.maximum_retry_delay.whole_seconds());
        let audited = retry_transaction(self.limits.maximum_transaction_retries, || {
            let actor = actor.to_owned();
            self.worker_database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(current) = candidate.reload(tx, pass, now).await? else {
                            return Ok(false);
                        };
                        let examine_after = match (pass, current.reconciliation_deadline) {
                            (QueuePass::Claim, Some(deadline)) => retry_at.min(deadline),
                            _ => retry_at,
                        };
                        let audited_kinds = current.reconciliation_failure_kinds;
                        let updated = tx
                            .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                                &current.id,
                                current.row_version,
                                exact_background_state(&current.state),
                                UpdateAiProviderBackgroundSubmissionRecordInput {
                                    reconciliation_examine_after: Some(examine_after),
                                    reconciliation_failure_kinds: Some(
                                        audited_kinds | reason.bit(),
                                    ),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_))
                            || audited_kinds & reason.bit() != 0
                        {
                            return Ok(false);
                        }
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: "system".to_owned(),
                            actor_subject: actor,
                            action: "postpone_provider_background_reconciliation".to_owned(),
                            resource_kind: "ai_provider_background_submission".to_owned(),
                            resource_reference: current.id.to_string(),
                            outcome: "failed".to_owned(),
                            reason_code: reason.code().to_owned(),
                            correlation_id: current.id.to_string(),
                            causation_id: Some(current.run_id.to_string()),
                            policy_version: Some(
                                "provider-background-reconciliation-v1".to_owned(),
                            ),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(true)
                    })
                })
        })
        .await?;
        // The identifiers are in the audit row only: this module redacts them
        // everywhere else.
        match (audited, reason) {
            (true, PostponeReason::SessionEnded) => tracing::info!(
                code = reason.code(),
                "AI background submission of an ended session waits for its deadline"
            ),
            (true, _) => tracing::warn!(
                code = reason.code(),
                "AI background submission failed validation and was postponed"
            ),
            (false, _) => tracing::debug!(
                code = reason.code(),
                "AI background submission was postponed again or changed meanwhile"
            ),
        }
        Ok(())
    }
}
