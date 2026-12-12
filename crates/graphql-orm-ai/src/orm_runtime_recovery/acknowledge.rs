use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use uuid::Uuid;

use super::anchor::{AnchorRotation, with_anchor_generation};
use super::closure::{fence_epochless_leases, verify_closure};
use super::ledger::{
    EPOCH_STATE_LIVE, PreparedEpoch, current_epoch, epoch_is_local_restore_closure, insert_epoch,
    next_sequence,
};
use super::service::OrmAiRuntimeRecoveryService;
use super::types::{
    MAXIMUM_ACKNOWLEDGEMENT_REASON_BYTES, MAXIMUM_OPERATOR_SUBJECT_BYTES,
    MAXIMUM_TRANSACTION_ATTEMPTS, map_transaction, retryable, valid_text,
};
use crate::orm_runs::canonical_second;
use crate::persistence::{AiAuditEventRecord, CreateAiAuditEventRecordInput};
use crate::runtime::ai_schema_module_fingerprint;
use crate::{AiError, AiRuntimeReadinessProof};

impl OrmAiRuntimeRecoveryService {
    /// Records an operator's acknowledgement of a reviewed restore and a new
    /// live epoch, then returns its readiness proof.
    ///
    /// `reconciled_epoch_id` must be this store's current epoch, recorded by
    /// [`Self::reconcile_restore`] on this deployment. A restore-closure row
    /// that arrived with a portable backup is refused. The transaction
    /// re-verifies that no reusable approval or held lease exists, then
    /// records the operator subject and reason in the ledger and an
    /// `ai.runtime.restore_acknowledged` audit event.
    ///
    /// The acknowledgement accepts the plan's unresolved fatal issues,
    /// including audits this release does not implement. It does not retry
    /// any closed run: use the run-disposition service for that.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty, oversized, or
    /// control-character subject or reason, [`AiError::Conflict`] when
    /// `reconciled_epoch_id` is not the store's current locally recorded
    /// restore closure for the compiled module, and
    /// [`AiError::PersistenceFailed`] when closure no longer holds or
    /// persistence fails.
    pub async fn acknowledge_reviewed_restore(
        &self,
        reconciled_epoch_id: Uuid,
        operator_subject: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<AiRuntimeReadinessProof, AiError> {
        let operator_subject = operator_subject.into();
        let reason = reason.into();
        if !valid_text(&operator_subject, MAXIMUM_OPERATOR_SUBJECT_BYTES)
            || !valid_text(&reason, MAXIMUM_ACKNOWLEDGEMENT_REASON_BYTES)
        {
            return Err(AiError::InvalidInput(
                "invalid restore acknowledgement".to_owned(),
            ));
        }
        let module_fingerprint = ai_schema_module_fingerprint()?;
        // The operator's acknowledgement is what re-establishes the anchor
        // after a restore or a lost anchor, so it does not require a match.
        let _rotation_lease = self.lock_anchor_rotation().await?;
        let anchor = self.stage_anchor().await?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .acknowledge_once(
                    module_fingerprint.clone(),
                    reconciled_epoch_id,
                    operator_subject.clone(),
                    reason.clone(),
                    anchor.clone(),
                )
                .await
            {
                Ok(Ok(proof)) => {
                    self.commit_anchor(anchor).await?;
                    return Ok(proof);
                }
                Ok(result) => return result,
                Err(error) if attempt < MAXIMUM_TRANSACTION_ATTEMPTS && retryable(&error) => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
    }

    /// Records an operator's acknowledgement that this store was upgraded in
    /// place, not restored, and records its first live epoch.
    ///
    /// An existing store upgraded to this release starts with an empty
    /// ledger over existing runs, approvals or consents, which
    /// [`Self::readiness_proof`] cannot tell apart from a backup taken before
    /// any epoch existed. The operator tells the crate which it is. Use this
    /// only for a store that was never restored: choosing it for a restored
    /// store reopens approvals consumed after the backup. Use
    /// [`Self::reconcile_restore`] and [`Self::acknowledge_reviewed_restore`]
    /// for a restored store.
    ///
    /// One transaction requires an empty ledger, expires every lease that was
    /// granted before epochs existed so its worker re-claims through ordinary
    /// lease recovery, and records the first live epoch with the operator
    /// subject and reason, plus an `ai.runtime.in_place_upgrade_acknowledged`
    /// audit event. Runs, approvals and egress consents are otherwise left
    /// unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty, oversized, or
    /// control-character subject or reason, [`AiError::Conflict`] when the
    /// ledger already has any row, [`AiError::InvalidConfiguration`] when the
    /// lease pass reaches its bound, and [`AiError::PersistenceFailed`] for
    /// persistence failure.
    pub async fn acknowledge_in_place_upgrade(
        &self,
        operator_subject: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<AiRuntimeReadinessProof, AiError> {
        let operator_subject = operator_subject.into();
        let reason = reason.into();
        if !valid_text(&operator_subject, MAXIMUM_OPERATOR_SUBJECT_BYTES)
            || !valid_text(&reason, MAXIMUM_ACKNOWLEDGEMENT_REASON_BYTES)
        {
            return Err(AiError::InvalidInput(
                "invalid in-place upgrade acknowledgement".to_owned(),
            ));
        }
        let module_fingerprint = ai_schema_module_fingerprint()?;
        let _rotation_lease = self.lock_anchor_rotation().await?;
        let anchor = self.stage_anchor().await?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .acknowledge_upgrade_once(
                    module_fingerprint.clone(),
                    operator_subject.clone(),
                    reason.clone(),
                    anchor.clone(),
                )
                .await
            {
                Ok(Ok(proof)) => {
                    self.commit_anchor(anchor).await?;
                    return Ok(proof);
                }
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
        reason = "upgrade acknowledgement separates application refusals from ORM transaction failures"
    )]
    async fn acknowledge_upgrade_once(
        &self,
        module_fingerprint: String,
        operator_subject: String,
        reason: String,
        anchor: Option<AnchorRotation>,
    ) -> Result<Result<AiRuntimeReadinessProof, AiError>, TransactionError> {
        let now = canonical_second(self.clock.now()).unix_timestamp();
        let limits = self.limits;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    if current_epoch(tx).await?.is_some() {
                        return Ok(Err(AiError::Conflict));
                    }
                    let leases_fenced =
                        fence_epochless_leases(tx, limits.maximum_runs(), now).await?;
                    let epoch_id = Uuid::new_v4();
                    insert_epoch(
                        tx,
                        PreparedEpoch {
                            id: epoch_id,
                            sequence: 1,
                            module_fingerprint: module_fingerprint.clone(),
                            state: EPOCH_STATE_LIVE,
                            fatal_issue_count: 0,
                            warning_count: 0,
                            action_counts: with_anchor_generation(
                                serde_json::json!({
                                    "transition": "in_place_upgrade_acknowledged",
                                    "leasesFenced": leases_fenced,
                                    "reason": reason,
                                }),
                                anchor.as_ref(),
                            ),
                            operator_subject: Some(operator_subject.clone()),
                            now,
                        },
                    )
                    .await?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "operator".to_owned(),
                        actor_subject: operator_subject,
                        action: "ai.runtime.in_place_upgrade_acknowledged".to_owned(),
                        resource_kind: "ai_runtime_recovery".to_owned(),
                        resource_reference: epoch_id.to_string(),
                        outcome: "allowed".to_owned(),
                        reason_code: "in_place_upgrade_acknowledged".to_owned(),
                        correlation_id: epoch_id.to_string(),
                        causation_id: None,
                        policy_version: None,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(Ok(AiRuntimeReadinessProof::new(
                        module_fingerprint,
                        epoch_id,
                    )))
                })
            })
            .await
    }

    #[allow(
        clippy::result_large_err,
        reason = "restore acknowledgement keeps its epoch-bound outcome separate from ORM transaction failures"
    )]
    async fn acknowledge_once(
        &self,
        module_fingerprint: String,
        reconciled_epoch_id: Uuid,
        operator_subject: String,
        reason: String,
        anchor: Option<AnchorRotation>,
    ) -> Result<Result<AiRuntimeReadinessProof, AiError>, TransactionError> {
        let now = canonical_second(self.clock.now()).unix_timestamp();
        let limits = self.limits;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let Some(current) = current_epoch(tx).await? else {
                        return Ok(Err(AiError::Conflict));
                    };
                    if current.id != reconciled_epoch_id
                        || !epoch_is_local_restore_closure(&current)
                        || current.module_fingerprint != module_fingerprint
                    {
                        return Ok(Err(AiError::Conflict));
                    }
                    verify_closure(tx, limits, false).await?;
                    let epoch_id = Uuid::new_v4();
                    insert_epoch(
                        tx,
                        PreparedEpoch {
                            id: epoch_id,
                            sequence: next_sequence(current.epoch_sequence)?,
                            module_fingerprint: module_fingerprint.clone(),
                            state: EPOCH_STATE_LIVE,
                            fatal_issue_count: 0,
                            warning_count: 0,
                            action_counts: with_anchor_generation(
                                serde_json::json!({
                                    "transition": "restore_acknowledged",
                                    "reconciledEpochId": current.id,
                                    "reconciledFatalIssueCount": current.fatal_issue_count,
                                    "reason": reason,
                                }),
                                anchor.as_ref(),
                            ),
                            operator_subject: Some(operator_subject.clone()),
                            now,
                        },
                    )
                    .await?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "operator".to_owned(),
                        actor_subject: operator_subject,
                        action: "ai.runtime.restore_acknowledged".to_owned(),
                        resource_kind: "ai_runtime_recovery".to_owned(),
                        resource_reference: epoch_id.to_string(),
                        outcome: "allowed".to_owned(),
                        reason_code: "restore_acknowledged".to_owned(),
                        correlation_id: current.id.to_string(),
                        causation_id: Some(current.id.to_string()),
                        policy_version: None,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(Ok(AiRuntimeReadinessProof::new(
                        module_fingerprint,
                        epoch_id,
                    )))
                })
            })
            .await
    }
}
