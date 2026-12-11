use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, PaginationConfig, TransactionError, TransactionMode,
};
use uuid::Uuid;

use super::anchor::{
    AiRuntimeEpochAnchor, AiRuntimeEpochAnchorStore, AnchorRotation, MAXIMUM_ANCHOR_ATTEMPTS,
    anchor_generation, new_anchor_generation, with_anchor_generation,
};
use super::ledger::{
    EPOCH_STATE_LIVE, PreparedEpoch, current_epoch, epoch_is_live, holds_prior_ai_state,
    insert_epoch, next_sequence,
};
use super::types::{MAXIMUM_TRANSACTION_ATTEMPTS, Readiness, map_transaction, retryable};
use crate::orm_runs::canonical_second;
use crate::persistence::{AiRuntimeRecoveryRecord, UpdateAiRuntimeRecoveryRecordInput};
use crate::runtime::ai_schema_module_fingerprint;
use crate::{
    AiError, AiOrmBackend, AiRestoreCollectorLimits, AiRuntimeReadinessProof, AiRuntimeStartGate,
};

/// Generated-ORM recovery epoch ledger and restore-closure applier.
///
/// This is the only producer of [`AiRuntimeReadinessProof`]. Every epoch
/// transition runs in one state-machine transaction. Use one service per
/// store, and open each runtime only with a proof from the store its workers
/// use: leases carry the epoch they were granted under, and gate-guarded
/// services refuse a lease whose epoch is not the gate's.
#[derive(Clone)]
pub struct OrmAiRuntimeRecoveryService {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiRestoreCollectorLimits,
    pub(super) epoch_anchor: Option<Arc<dyn AiRuntimeEpochAnchorStore>>,
}

impl OrmAiRuntimeRecoveryService {
    /// Creates a recovery service with conservative default bounds.
    pub fn new(database: Database<AiOrmBackend>, clock: Arc<dyn Clock>) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database: database.with_pagination_config(PaginationConfig::unbounded()),
            clock,
            limits: AiRestoreCollectorLimits::default(),
            epoch_anchor: None,
        }
    }

    /// Anchors this store's recovery ledger to a value the host keeps
    /// outside the database, so a file-level or physical database restore
    /// starts closed.
    ///
    /// Without an anchor, a copied SQLite file or a PostgreSQL base backup
    /// restores the deployment-local marker with the rows and reopens as an
    /// ordinary restart. With one, [`Self::readiness_proof`] refuses unless
    /// the live epoch carries a generation the anchor holds, and rotates the
    /// generation on every successful open. See [`AiRuntimeEpochAnchor`] for
    /// what this does and does not detect.
    ///
    /// The first open after enabling the anchor adopts a live epoch that was
    /// never anchored. From then on:
    ///
    /// - an epoch whose generation the anchor does not hold refuses;
    /// - an anchored epoch with an empty or missing anchor refuses;
    /// - an empty ledger refuses while the anchor holds a generation, because
    ///   the host has opened some other store with it.
    ///
    /// A refused store reopens through [`Self::reconcile_restore`] and
    /// [`Self::acknowledge_reviewed_restore`], which record a new live epoch
    /// and re-establish the anchor. Give every service that mints proofs or
    /// acknowledges restores for this store the same anchor storage.
    #[must_use]
    pub fn with_epoch_anchor(mut self, anchor: Arc<dyn AiRuntimeEpochAnchorStore>) -> Self {
        self.epoch_anchor = Some(anchor);
        self
    }

    /// Overrides the deployment-owned bounds on rows one closure pass may
    /// touch. Exceeding a bound aborts the transaction, changes nothing, and
    /// returns [`AiError::InvalidConfiguration`].
    #[must_use]
    pub fn with_limits(mut self, limits: AiRestoreCollectorLimits) -> Self {
        self.limits = limits;
        self
    }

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

    /// Stages a generation for an epoch an acknowledgement is about to
    /// record, keeping the generation the host already holds.
    pub(super) async fn lock_anchor_rotation(&self) -> Result<Option<Box<dyn Send>>, AiError> {
        match &self.epoch_anchor {
            Some(store) => store.lock_rotation().await.map(Some),
            None => Ok(None),
        }
    }

    pub(super) async fn stage_anchor(&self) -> Result<Option<AnchorRotation>, AiError> {
        let Some(store) = &self.epoch_anchor else {
            return Ok(None);
        };
        let expected = store.load().await?;
        let held = expected.clone().unwrap_or_default();
        // A previous final CAS may have failed after commit. Preserve the
        // generation actually in the database before replacing its pending
        // slot, so cancellation before this transaction cannot discard it.
        let recorded = self
            .database
            .transaction(TransactionMode::StateMachine, |tx| {
                Box::pin(async move {
                    Ok(current_epoch(tx)
                        .await?
                        .and_then(|epoch| anchor_generation(&epoch).map(str::to_owned)))
                })
            })
            .await
            .map_err(map_transaction)?;
        let generation = recorded
            .filter(|recorded| held.held().contains(recorded))
            .or_else(|| held.generation.clone());
        let next = new_anchor_generation();
        let staged = AiRuntimeEpochAnchor {
            generation,
            pending_generation: Some(next.clone()),
        };
        if !store.compare_exchange(expected.as_ref(), &staged).await? {
            return Err(AiError::Conflict);
        }
        Ok(Some(AnchorRotation {
            held: held.held(),
            staged,
            next,
        }))
    }

    /// Finalize only the value staged by this rotation.
    pub(super) async fn commit_anchor(
        &self,
        rotation: Option<AnchorRotation>,
    ) -> Result<(), AiError> {
        if let (Some(store), Some(rotation)) = (&self.epoch_anchor, rotation) {
            let committed = AiRuntimeEpochAnchor {
                generation: Some(rotation.next),
                pending_generation: None,
            };
            if !store
                .compare_exchange(Some(&rotation.staged), &committed)
                .await?
            {
                return Err(AiError::Conflict);
            }
        }
        Ok(())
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
