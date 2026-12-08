use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use uuid::Uuid;

use super::anchor::{AnchorRotation, with_anchor_generation};
use super::ledger::{
    EPOCH_STATE_LIVE, MAXIMUM_TRANSACTION_ATTEMPTS, PreparedEpoch, current_epoch, epoch_is_live,
    holds_prior_ai_state, insert_epoch, map_transaction, next_sequence, retryable,
};
use super::types::OrmAiRuntimeRecoveryService;
use crate::orm_runs::canonical_second;
use crate::persistence::{AiRuntimeRecoveryRecord, UpdateAiRuntimeRecoveryRecordInput};
use crate::runtime::ai_schema_module_fingerprint;
use crate::{AiError, AiRuntimeReadinessProof, AiRuntimeStartGate};

/// Times one open re-reads the host anchor before it treats a mismatch as a
/// restore. A second instance opening at the same moment rotates the anchor
/// between this instance's read and its transaction.
const MAXIMUM_ANCHOR_ATTEMPTS: usize = 3;

/// Outcome of one readiness transaction.
enum Readiness {
    Proof(AiRuntimeReadinessProof),
    Refused(AiError),
    /// The live epoch does not carry a generation the host anchor holds.
    AnchorMismatch,
}

impl OrmAiRuntimeRecoveryService {
    /// Mints the proof that opens a runtime start gate for this store,
    /// recording an epoch when needed.
    ///
    /// - A live current epoch for the compiled module returns a proof
    ///   without writing, so ordinary restarts keep their runs and approvals.
    /// - A live epoch for an earlier module fingerprint (an in-place upgrade)
    ///   records a live successor epoch without repairs.
    /// - An empty ledger on a store with no runs, approvals or egress
    ///   consents (a new store) records the first live epoch.
    /// - An empty ledger on a store that already holds any of them refuses.
    ///   It may be a store upgraded in place from a release without this
    ///   ledger, or a backup taken before any epoch existed. The operator
    ///   decides: [`Self::acknowledge_in_place_upgrade`] for an in-place
    ///   upgrade, or [`Self::reconcile_restore`] and
    ///   [`Self::acknowledge_reviewed_restore`] for a restore.
    /// - A current epoch that is not live refuses. That includes every epoch
    ///   restored from a portable backup and every restore-closure epoch; run
    ///   [`Self::reconcile_restore`] and
    ///   [`Self::acknowledge_reviewed_restore`].
    /// - With [`Self::with_epoch_anchor`], a live epoch whose anchor
    ///   generation the host does not hold refuses: the store was restored
    ///   at file level, or the anchor was lost. A successful call rotates the
    ///   generation, so calling this on a timer bounds how recent a restored
    ///   image can be and still go undetected.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::RuntimeNotReady`] when the current epoch is not
    /// live, an empty ledger sits on existing AI state, or the host anchor
    /// does not match the store; the anchor store's own error when the
    /// anchor cannot be read or written; and [`AiError::PersistenceFailed`]
    /// or [`AiError::Conflict`] for persistence failure.
    pub async fn readiness_proof(&self) -> Result<AiRuntimeReadinessProof, AiError> {
        let _rotation_lease = self.lock_anchor_rotation().await?;
        let module_fingerprint = ai_schema_module_fingerprint()?;
        let Some(_anchor_store) = &self.epoch_anchor else {
            return match self.readiness_retrying(module_fingerprint, None).await? {
                Readiness::Proof(proof) => Ok(proof),
                Readiness::Refused(error) => Err(error),
                Readiness::AnchorMismatch => Err(AiError::RuntimeNotReady),
            };
        };
        for _ in 0..MAXIMUM_ANCHOR_ATTEMPTS {
            let rotation = self.stage_anchor().await?.ok_or(AiError::Conflict)?;
            match self
                .readiness_retrying(module_fingerprint.clone(), Some(rotation.clone()))
                .await?
            {
                Readiness::Proof(proof) => {
                    self.commit_anchor(Some(rotation)).await?;
                    return Ok(proof);
                }
                Readiness::Refused(error) => return Err(error),
                Readiness::AnchorMismatch => tokio::task::yield_now().await,
            }
        }
        Err(AiError::RuntimeNotReady)
    }

    async fn readiness_retrying(
        &self,
        module_fingerprint: String,
        anchor: Option<AnchorRotation>,
    ) -> Result<Readiness, AiError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .readiness_once(module_fingerprint.clone(), anchor.clone())
                .await
            {
                Ok(result) => return Ok(result),
                Err(error) if attempt < MAXIMUM_TRANSACTION_ATTEMPTS && retryable(&error) => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
    }

    /// Mints a proof for this store and opens `gate` with it.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::readiness_proof`] and
    /// [`AiRuntimeStartGate::open`].
    pub async fn open_start_gate(&self, gate: &AiRuntimeStartGate) -> Result<Uuid, AiError> {
        let proof = self.readiness_proof().await?;
        gate.open(&proof)?;
        Ok(proof.epoch_id())
    }

    #[allow(
        clippy::result_large_err,
        reason = "readiness checks preserve the ORM transaction failure for retry classification"
    )]
    async fn readiness_once(
        &self,
        module_fingerprint: String,
        anchor: Option<AnchorRotation>,
    ) -> Result<Readiness, TransactionError> {
        let now = canonical_second(self.clock.now()).unix_timestamp();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = current_epoch(tx).await?;
                    let (sequence, action_counts) = match current {
                        Some(epoch) if !epoch_is_live(&epoch) => {
                            return Ok(Readiness::Refused(AiError::RuntimeNotReady));
                        }
                        Some(epoch)
                            if anchor.as_ref().is_some_and(|anchor| !anchor.admits(&epoch)) =>
                        {
                            return Ok(Readiness::AnchorMismatch);
                        }
                        Some(epoch) if epoch.module_fingerprint == module_fingerprint => {
                            if let Some(anchor) = &anchor {
                                let outcome = tx
                                    .compare_and_swap::<AiRuntimeRecoveryRecord>(
                                        &epoch.id,
                                        epoch.row_version,
                                        Default::default(),
                                        UpdateAiRuntimeRecoveryRecordInput {
                                            action_counts: Some(with_anchor_generation(
                                                epoch.action_counts.clone(),
                                                Some(anchor),
                                            )),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                            return Ok(Readiness::Proof(AiRuntimeReadinessProof::new(
                                module_fingerprint,
                                epoch.id,
                            )));
                        }
                        Some(epoch) => (
                            next_sequence(epoch.epoch_sequence)?,
                            serde_json::json!({
                                "transition": "module_upgrade",
                                "previousEpochId": epoch.id,
                            }),
                        ),
                        None => {
                            // An empty ledger with existing AI state may be a
                            // backup taken before any epoch existed. Only a
                            // store with no runs, approvals or consents opens
                            // without reconcile and acknowledgement.
                            if holds_prior_ai_state(tx).await? {
                                return Ok(Readiness::Refused(AiError::RuntimeNotReady));
                            }
                            // A host that already holds a generation anchored
                            // some other store with it. This one is not it.
                            if anchor
                                .as_ref()
                                .is_some_and(|anchor| !anchor.held.is_empty())
                            {
                                return Ok(Readiness::AnchorMismatch);
                            }
                            (1, serde_json::json!({"transition": "first_epoch"}))
                        }
                    };
                    let epoch_id = Uuid::new_v4();
                    insert_epoch(
                        tx,
                        PreparedEpoch {
                            id: epoch_id,
                            sequence,
                            module_fingerprint: module_fingerprint.clone(),
                            state: EPOCH_STATE_LIVE,
                            fatal_issue_count: 0,
                            warning_count: 0,
                            action_counts: with_anchor_generation(action_counts, anchor.as_ref()),
                            operator_subject: None,
                            now,
                        },
                    )
                    .await?;
                    Ok(Readiness::Proof(AiRuntimeReadinessProof::new(
                        module_fingerprint,
                        epoch_id,
                    )))
                })
            })
            .await
    }
}
