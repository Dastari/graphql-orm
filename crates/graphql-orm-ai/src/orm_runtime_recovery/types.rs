use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::PaginationConfig;
use uuid::Uuid;

use super::anchor::AiRuntimeEpochAnchorStore;
use crate::{AiCollectedRestorePlan, AiOrmBackend, AiRestoreCollectorLimits};

/// Redacted counts of the closure repairs one epoch transition applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct AiRuntimeClosureCounts {
    pub(super) approvals_expired: u64,
    pub(super) egress_consents_revoked: u64,
    pub(super) runs_recovery_required: u64,
}

impl AiRuntimeClosureCounts {
    /// Pending, approved, or resume-claimed approvals moved to `expired`.
    pub const fn approvals_expired(self) -> u64 {
        self.approvals_expired
    }

    /// Unrevoked egress consents revoked by a restore.
    pub const fn egress_consents_revoked(self) -> u64 {
        self.egress_consents_revoked
    }

    /// Non-terminal runs moved to `RecoveryRequired` with a new generation.
    pub const fn runs_recovery_required(self) -> u64 {
        self.runs_recovery_required
    }

    pub(super) const fn is_empty(self) -> bool {
        self.approvals_expired == 0
            && self.egress_consents_revoked == 0
            && self.runs_recovery_required == 0
    }
}

/// Result of applying runtime closure to a restored store.
///
/// The recorded restore-closure epoch is never live. Review the plan and the
/// closed runs, then call
/// [`OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore`] with
/// [`Self::epoch_id`] to record a live epoch.
#[derive(Debug)]
pub struct AiAppliedRestore {
    pub(super) epoch_id: Uuid,
    pub(super) plan: AiCollectedRestorePlan,
    pub(super) closure: AiRuntimeClosureCounts,
    pub(super) repeated: bool,
}

impl AiAppliedRestore {
    /// Restore-closure epoch to acknowledge.
    pub const fn epoch_id(&self) -> Uuid {
        self.epoch_id
    }

    /// Collected plan for operator review. Its fatal issues include audits
    /// this release does not implement.
    pub fn plan(&self) -> &AiCollectedRestorePlan {
        &self.plan
    }

    /// Closure repairs applied by this call.
    pub const fn closure(&self) -> AiRuntimeClosureCounts {
        self.closure
    }

    /// Whether this call found the store already closed by an earlier
    /// reconcile on this deployment, changed nothing, and returned that
    /// epoch instead of recording another.
    pub const fn is_repeat(&self) -> bool {
        self.repeated
    }
}

/// Generated-ORM recovery epoch ledger and restore-closure applier.
///
/// This is the only producer of [`AiRuntimeReadinessProof`](crate::AiRuntimeReadinessProof). Every epoch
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
    /// generation on every successful open. See [`AiRuntimeEpochAnchor`](super::AiRuntimeEpochAnchor) for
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
    /// returns [`AiError::InvalidConfiguration`](crate::AiError::InvalidConfiguration).
    #[must_use]
    pub fn with_limits(mut self, limits: AiRestoreCollectorLimits) -> Self {
        self.limits = limits;
        self
    }
}
