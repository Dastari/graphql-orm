//! Postponement and audit of submissions with a stored defect.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::exact_background_state;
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

impl OrmAiOpenAiBackgroundReconciliationService {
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
    pub(super) async fn postpone_invalid_submission(
        &self,
        pass: QueuePass,
        candidate: QueueCandidate,
        actor: &str,
        now: OffsetDateTime,
    ) -> Result<(), AiError> {
        let retry_at = now
            .checked_add(self.limits.maximum_retry_delay)
            .ok_or(AiError::PersistenceFailed)?
            .unix_timestamp();
        let now = now.unix_timestamp();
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
        .await
        .map_err(map_transaction)?;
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
