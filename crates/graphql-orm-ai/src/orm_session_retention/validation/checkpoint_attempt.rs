//! Checks that a run checkpoint was written by an attempt of its own run.
//!
//! Each claim of a run and each restore raises the run's lease generation,
//! while a checkpoint keeps the generation it was written under. A checkpoint
//! is therefore checked against its own attempt: attempts are append-only, are
//! never purged, and carry each generation of a run only once. Nothing here
//! decides whether a lease is live.

use std::collections::HashMap;

use uuid::Uuid;

use crate::persistence::{AiRunAttemptRecord, AiRunCheckpointRetentionProjection};

/// Whether an attempt of the checkpoint's run wrote the checkpoint.
///
/// `attempts` holds the attempt rows that could be read. A checkpoint of the
/// run's last generation fits without one, because its run and generation
/// already name the attempt. Any other one needs the row: an earlier generation
/// proves nothing by itself, and a row policy may hide the attempt.
pub(in crate::orm_session_retention) fn checkpoint_fits_attempt(
    checkpoint: &AiRunCheckpointRetentionProjection,
    run_lease_generation: i64,
    attempts: &HashMap<Uuid, AiRunAttemptRecord>,
) -> bool {
    if checkpoint.lease_generation <= 0 || checkpoint.lease_generation > run_lease_generation {
        return false;
    }
    match attempts.get(&checkpoint.attempt_id) {
        Some(attempt) => {
            attempt.run_id == checkpoint.run_id
                && attempt.lease_generation == checkpoint.lease_generation
        }
        None => checkpoint.lease_generation == run_lease_generation,
    }
}
