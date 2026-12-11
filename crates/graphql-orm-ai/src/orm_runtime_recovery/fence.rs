use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::ledger::{current_epoch, epoch_is_live};
use crate::{AiOrmBackend, AiRunLease, AiRuntimeStartGate};

/// Public message carried by the closed-epoch refusal inside a transaction.
pub(crate) const RUNTIME_EPOCH_NOT_LIVE: &str = "AI runtime recovery epoch is not live";

/// Requires a live current epoch inside a transaction and returns its ID.
///
/// An empty ledger is not live: nothing may be claimed or consumed until
/// [`OrmAiRuntimeRecoveryService::readiness_proof`](super::OrmAiRuntimeRecoveryService::readiness_proof)
/// records the first epoch.
pub(crate) async fn require_live_epoch(
    tx: &mut MutationContext<'_, AiOrmBackend>,
) -> Result<Uuid, OrmPublicError> {
    match current_epoch(tx).await? {
        Some(epoch) if epoch_is_live(&epoch) => Ok(epoch.id),
        _ => Err(epoch_not_live()),
    }
}

/// Whether `gate` is open for the epoch `lease` was granted under.
///
/// Combined with the in-transaction lease validation, which requires the
/// lease's epoch to be the store's current live epoch, this binds an open
/// gate to the store whose live epoch minted its proof.
pub(crate) fn gate_admits_lease(gate: &AiRuntimeStartGate, lease: &AiRunLease) -> bool {
    gate.is_ready()
        && lease.recovery_epoch_id().is_some()
        && gate.epoch_id() == lease.recovery_epoch_id()
}

/// Requires, inside a transaction, that `gate` is open for this store's
/// current live epoch. Used by gate-guarded store paths that hold no run
/// lease.
#[cfg_attr(not(feature = "provider-openai-core"), allow(dead_code))]
pub(crate) async fn require_gate_epoch(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    gate_epoch_id: Option<Uuid>,
) -> Result<(), OrmPublicError> {
    let live = require_live_epoch(tx).await?;
    if gate_epoch_id != Some(live) {
        return Err(epoch_not_live());
    }
    Ok(())
}

/// Whether a public error is the closed-epoch refusal.
pub(crate) fn is_epoch_not_live(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::ServiceUnavailable && error.message == RUNTIME_EPOCH_NOT_LIVE
}

fn epoch_not_live() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::ServiceUnavailable, RUNTIME_EPOCH_NOT_LIVE)
}
