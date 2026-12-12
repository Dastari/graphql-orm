//! What a pass does with a submission it could not claim or close.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    exact_background_state, is_submission_invalid, is_submission_link_missing,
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

impl QueuePass {
    /// Persisted in `reconciliation_failure_kinds`: never reuse a bit.
    const fn failure_bit(self) -> i64 {
        match self {
            Self::Claim => 1 << 0,
            Self::Expiry => 1 << 1,
        }
    }

    const fn failure_reason(self) -> &'static str {
        match self {
            Self::Claim => "background_submission_claim_invalid",
            Self::Expiry => "background_submission_expiry_invalid",
        }
    }
}

/// The first failures of one pass, and what it learned about them.
#[derive(Debug, Default)]
pub(super) struct PassFailures {
    refusal: Option<AiError>,
    defect: Option<AiError>,
    /// Whether a row that was not found certainly does not exist. Decided for
    /// the first missing row of the pass and kept for the rest.
    filtering_excluded: Option<bool>,
}

impl PassFailures {
    /// Whether a candidate failed for a reason that is not its own defect.
    pub(super) const fn refused(&self) -> bool {
        self.refusal.is_some()
    }

    /// The failure to report. A refusal goes first: no audit row records it.
    pub(super) fn into_error(self) -> Option<AiError> {
        self.refusal.or(self.defect)
    }

    /// Reports a refusal that the result of a successful pass does not show.
    pub(super) fn warn_of_refusal(&self) {
        if self.refused() {
            tracing::warn!(
                code = "background_submission_refused",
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
    /// and records the failure, so that the pass can go on. A stored defect
    /// postpones it; anything else only moves it behind the others.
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
        let defective = is_submission_invalid(error.public_error())
            || (link_missing
                && match failures.filtering_excluded {
                    Some(excluded) => excluded,
                    None => *failures
                        .filtering_excluded
                        .insert(self.filtering_excluded().await),
                });
        let moved = if defective {
            failures.defect.get_or_insert(map_transaction(error));
            self.postpone_invalid_submission(pass, candidate, actor, now)
                .await
        } else {
            failures.refusal.get_or_insert(if link_missing {
                // Perhaps only hidden: do not report it as absent.
                AiError::PersistenceFailed
            } else {
                map_transaction(error)
            });
            self.rotate_refused_submission(pass, candidate, now).await
        };
        match moved {
            Ok(()) => Ok(()),
            Err(error) if ends_pass(&error) => Err(map_transaction(error)),
            // The submission keeps its place. That must not stop the others.
            Err(error) => {
                failures.refusal.get_or_insert(map_transaction(error));
                Ok(())
            }
        }
    }

    /// Moves a submission behind the others without a delay: `now` is the last
    /// place among those that are due for another check, and it is due at once.
    /// Nothing proves that the cause is this submission, so nothing is audited
    /// and no defect is recorded. Without this, the refused submissions that
    /// are due longest would fill the window of every pass.
    #[allow(
        clippy::result_large_err,
        reason = "the caller tells a refused write from one that must end the pass"
    )]
    async fn rotate_refused_submission(
        &self,
        pass: QueuePass,
        candidate: QueueCandidate,
        now: OffsetDateTime,
    ) -> Result<(), TransactionError> {
        let now = now.unix_timestamp();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            self.worker_database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(current) = candidate.reload(tx, pass, now).await? else {
                            return Ok(());
                        };
                        if current.reconciliation_examine_after == now {
                            return Ok(());
                        }
                        // A lost race needs no second try: the row changed.
                        tx.compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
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
                        Ok(())
                    })
                })
        })
        .await
    }

    /// Leaves a submission with a stored defect alone for
    /// `maximum_retry_delay`, so that the passes until then reach the
    /// submissions behind it.
    ///
    /// Nothing else on the row changes: not its state, lease, due time or
    /// deadline, which validation reads. The submission is neither claimed nor
    /// closed, and is checked in full again afterwards. A failed claim never
    /// postpones past the deadline, where expiry takes over.
    ///
    /// The first failure of each [`QueuePass`] since the last claim writes one
    /// audit row and one warning. The kinds already audited are stored on the
    /// submission by the same compare-and-swap, so that bound holds across
    /// passes, workers and restarts. A submission that changed since the scan
    /// is left as it is.
    #[allow(
        clippy::result_large_err,
        reason = "the caller tells a refused write from one that must end the pass"
    )]
    pub(super) async fn postpone_invalid_submission(
        &self,
        pass: QueuePass,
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
                                        audited_kinds | pass.failure_bit(),
                                    ),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_))
                            || audited_kinds & pass.failure_bit() != 0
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
                            reason_code: pass.failure_reason().to_owned(),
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
        if audited {
            // The identifiers are in the audit row only: this module redacts
            // them everywhere else.
            tracing::warn!(
                code = pass.failure_reason(),
                "AI background submission failed validation and was postponed"
            );
        } else {
            tracing::debug!(
                code = pass.failure_reason(),
                "AI background submission failed validation again or changed meanwhile"
            );
        }
        Ok(())
    }
}
