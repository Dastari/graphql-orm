use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use uuid::Uuid;

use super::closure::{
    close_restored_runs, close_restored_submissions, expire_reusable_approvals,
    revoke_egress_consents, verify_closure,
};
use super::ledger::{
    EPOCH_STATE_RESTORE_CLOSED, PreparedEpoch, current_epoch, epoch_is_local_restore_closure,
    insert_epoch, next_sequence,
};
use super::service::OrmAiRuntimeRecoveryService;
use super::types::{
    AiAppliedRestore, AiRuntimeClosureCounts, MAXIMUM_OPERATOR_SUBJECT_BYTES,
    MAXIMUM_TRANSACTION_ATTEMPTS, map_transaction, retryable, valid_text,
};
use crate::orm_runs::canonical_second;
use crate::runtime::ai_schema_module_fingerprint;
use crate::{
    AiCollectedRestorePlan, AiError, AiRestoreIssueSeverity, AiRestoreReconciler,
    OrmAiRestoreFactCollector,
};

impl OrmAiRuntimeRecoveryService {
    /// Applies runtime closure to a restored store and records a
    /// restore-closure epoch, which is never live.
    ///
    /// The collector's audit configuration is re-bound to this service's
    /// database and collected here, so the plan always describes this store.
    /// One transaction then:
    ///
    /// 1. expires every pending, approved, or resume-claimed approval;
    /// 2. revokes every unrevoked egress consent;
    /// 3. moves every non-terminal run, including queued and unstarted ones,
    ///    to `RecoveryRequired` with its attempt and lease cleared and its
    ///    lease generation incremented, so operators decide what to retry
    ///    and work that ran after the backup is not repeated automatically;
    /// 4. moves every open provider background submission to
    ///    `recovery_required`, with an audit event, because its run no longer
    ///    waits for the provider. At most as many as runs may be open;
    /// 5. verifies that no reusable approval, unrevoked consent, or held
    ///    lease remains; and
    /// 6. records the restore-closure epoch, unless the store's current epoch
    ///    is already a restore closure recorded on this deployment and the
    ///    pass changed nothing, in which case it returns that epoch.
    ///
    /// Run it with every worker and writer stopped, after a portable restore
    /// or after any file-level or physical database restore. It never calls a
    /// provider or application tool.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an invalid fingerprint or
    /// operator subject, [`AiError::InvalidConfiguration`] when a bound is
    /// reached, [`AiError::Conflict`] when a row changed concurrently, and
    /// [`AiError::PersistenceFailed`] for malformed durable state or
    /// persistence failure. On error nothing is committed and the store
    /// stays closed.
    pub async fn reconcile_restore(
        &self,
        collector: &OrmAiRestoreFactCollector,
        snapshot_module_fingerprint: impl Into<String>,
        operator_subject: Option<String>,
    ) -> Result<AiAppliedRestore, AiError> {
        if operator_subject
            .as_deref()
            .is_some_and(|subject| !valid_text(subject, MAXIMUM_OPERATOR_SUBJECT_BYTES))
        {
            return Err(AiError::InvalidInput(
                "invalid restore operator subject".to_owned(),
            ));
        }
        let module_fingerprint = ai_schema_module_fingerprint()?;
        let collected = collector
            .rebind(self.database.clone())
            .collect(snapshot_module_fingerprint)
            .await?;
        let plan =
            AiRestoreReconciler::new(module_fingerprint.clone()).plan_collected(&collected)?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .reconcile_once(
                    module_fingerprint.clone(),
                    plan.clone(),
                    operator_subject.clone(),
                )
                .await
            {
                Ok(result) => return result,
                Err(error) if attempt < MAXIMUM_TRANSACTION_ATTEMPTS && retryable(&error) => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "restore reconciliation returns its recovery outcome separately from the ORM transaction failure"
    )]
    async fn reconcile_once(
        &self,
        module_fingerprint: String,
        plan: AiCollectedRestorePlan,
        operator_subject: Option<String>,
    ) -> Result<Result<AiAppliedRestore, AiError>, TransactionError> {
        let now = canonical_second(self.clock.now()).unix_timestamp();
        let limits = self.limits;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let mut counts = AiRuntimeClosureCounts::default();
                    expire_reusable_approvals(tx, limits.maximum_approvals(), &mut counts).await?;
                    revoke_egress_consents(tx, limits.maximum_egress_consents(), now, &mut counts)
                        .await?;
                    close_restored_runs(tx, limits.maximum_runs(), now, &mut counts).await?;
                    close_restored_submissions(tx, limits.maximum_runs(), &mut counts).await?;
                    verify_closure(tx, limits, true).await?;

                    let current = current_epoch(tx).await?;
                    if let Some(epoch) = &current
                        && counts.is_empty()
                        && epoch_is_local_restore_closure(epoch)
                        && epoch.module_fingerprint == module_fingerprint
                    {
                        return Ok(Ok(AiAppliedRestore {
                            epoch_id: epoch.id,
                            plan,
                            closure: counts,
                            repeated: true,
                        }));
                    }

                    let fatal_issue_count = plan.plan().fatal_issue_count();
                    let warning_count = plan
                        .plan()
                        .issues
                        .iter()
                        .filter(|issue| issue.severity == AiRestoreIssueSeverity::Warning)
                        .count() as u64;
                    let sequence = match &current {
                        Some(epoch) => next_sequence(epoch.epoch_sequence)?,
                        None => 1,
                    };
                    let epoch_id = Uuid::new_v4();
                    insert_epoch(
                        tx,
                        PreparedEpoch {
                            id: epoch_id,
                            sequence,
                            module_fingerprint,
                            state: EPOCH_STATE_RESTORE_CLOSED,
                            fatal_issue_count,
                            warning_count,
                            action_counts: serde_json::json!({
                                "transition": "restore_reconciled",
                                "factsDigest": plan.facts_digest(),
                                "planDigest": plan.plan_digest(),
                                "closure": counts,
                            }),
                            operator_subject,
                            now,
                        },
                    )
                    .await?;
                    Ok(Ok(AiAppliedRestore {
                        epoch_id,
                        plan,
                        closure: counts,
                        repeated: false,
                    }))
                })
            })
            .await
    }
}
