use async_trait::async_trait;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::ledger::{current_epoch, map_transaction};
use super::types::OrmAiRuntimeRecoveryService;
use crate::AiError;
use crate::persistence::AiRuntimeRecoveryRecord;

/// Key of the anchor generation inside a live epoch's `action_counts`.
const ANCHOR_GENERATION_KEY: &str = "anchorGeneration";

/// Host-held anchor of the recovery epoch ledger, kept outside the database.
///
/// Every successful [`OrmAiRuntimeRecoveryService::readiness_proof`] of a
/// service built [`OrmAiRuntimeRecoveryService::with_epoch_anchor`] writes a
/// new random generation to the store's live epoch and to this anchor. A
/// database file or base backup restored from an earlier moment carries an
/// earlier generation, which no longer matches the anchor, so the restored
/// store stays closed without an operator having to remember to close it.
///
/// The value is not a secret and grants nothing: it is two random
/// identifiers. What matters is where it is kept. It must not live in the
/// database it anchors or in anything restored together with that database.
///
/// What the anchor does not detect: a restore of an image taken since the
/// last rotation. Nothing outside the database has changed in that window.
/// Call `readiness_proof` on a timer to bound it; each call rotates.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AiRuntimeEpochAnchor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pending_generation: Option<String>,
}

impl AiRuntimeEpochAnchor {
    /// Generation the store's live epoch carried after the last completed
    /// open.
    pub fn generation(&self) -> Option<&str> {
        self.generation.as_deref()
    }

    /// Generation an open staged before its transaction. It is the live
    /// epoch's generation when that open committed and then failed before
    /// updating the anchor.
    pub fn pending_generation(&self) -> Option<&str> {
        self.pending_generation.as_deref()
    }

    pub(super) fn held(&self) -> Vec<String> {
        self.generation
            .iter()
            .chain(self.pending_generation.iter())
            .cloned()
            .collect()
    }
}

/// Host storage for one [`AiRuntimeEpochAnchor`], outside the database.
///
/// One anchor belongs to one store. Every instance that opens that store
/// must share the same anchor storage: a per-instance anchor makes every
/// other instance's rotation look like a restore. `compare_exchange` must be
/// durable and atomic across all instances. `lock_rotation` must serialize
/// the entire rotation across those instances, including the database commit
/// and final CAS.
///
/// A file on a volume that is not part of the database backup, a secret or
/// configuration store entry, or a row in a different database are all
/// suitable. Losing the anchor closes the runtime: the store's live epoch
/// carries a generation the host can no longer present. Recover with
/// [`OrmAiRuntimeRecoveryService::reconcile_restore`] and
/// [`OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore`], which
/// re-establish the anchor.
#[async_trait]
pub trait AiRuntimeEpochAnchorStore: Send + Sync {
    /// Returns the stored anchor, or `None` when none was ever stored.
    ///
    /// # Errors
    ///
    /// Returns an error when the anchor cannot be read. The runtime then
    /// stays closed; an unreadable anchor is never treated as absent.
    async fn load(&self) -> Result<Option<AiRuntimeEpochAnchor>, AiError>;

    /// Acquires an exclusive rotation lease shared by every opener of this store.
    /// The lease must remain exclusive until the returned guard is dropped,
    /// including across processes. Use a distributed store lock or a database
    /// advisory lock on a dedicated connection. Cancellation must release it.
    ///
    /// # Errors
    /// Returns an error if exclusive ownership cannot be acquired.
    async fn lock_rotation(&self) -> Result<Box<dyn Send>, AiError>;

    /// Atomically replaces the anchor only if its current value equals `expected`.
    /// Returns false without writing when another writer won. An absent value
    /// is distinct from a stored empty anchor. Success must be durable.
    ///
    /// # Errors
    ///
    /// Returns an error when the anchor cannot be stored. The runtime then
    /// stays closed.
    async fn compare_exchange(
        &self,
        expected: Option<&AiRuntimeEpochAnchor>,
        anchor: &AiRuntimeEpochAnchor,
    ) -> Result<bool, AiError>;
}

/// The anchor state one open presents to its transaction.
#[derive(Clone, Debug)]
pub(super) struct AnchorRotation {
    /// Generations the host held before this open staged its own.
    pub(super) held: Vec<String>,
    pub(super) staged: AiRuntimeEpochAnchor,
    /// Generation this open writes to the live epoch.
    pub(super) next: String,
}

impl AnchorRotation {
    /// Whether a live epoch's recorded generation is one the host holds. An
    /// epoch that was never anchored matches only a host that holds nothing,
    /// which is the first open after the anchor was enabled.
    pub(super) fn admits(&self, epoch: &AiRuntimeRecoveryRecord) -> bool {
        match anchor_generation(epoch) {
            Some(recorded) => self.held.iter().any(|held| held == recorded),
            None => self.held.is_empty(),
        }
    }
}

pub(super) fn anchor_generation(epoch: &AiRuntimeRecoveryRecord) -> Option<&str> {
    epoch
        .action_counts
        .get(ANCHOR_GENERATION_KEY)
        .and_then(serde_json::Value::as_str)
}

pub(super) fn new_anchor_generation() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(super) fn with_anchor_generation(
    mut action_counts: serde_json::Value,
    anchor: Option<&AnchorRotation>,
) -> serde_json::Value {
    if let (Some(anchor), Some(counts)) = (anchor, action_counts.as_object_mut()) {
        counts.insert(
            ANCHOR_GENERATION_KEY.to_owned(),
            serde_json::Value::String(anchor.next.clone()),
        );
    }
    action_counts
}

impl OrmAiRuntimeRecoveryService {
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
}
