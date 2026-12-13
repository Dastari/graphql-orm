//! Checks that a run checkpoint was written by an attempt of its own run.
//!
//! Each claim of a run and each restore raises the run's lease generation,
//! while a checkpoint keeps the generation it was written under. A checkpoint
//! is therefore checked against its own attempt: attempts are append-only, are
//! never purged, and carry each generation of a run only once. Nothing here
//! decides whether a lease is live.

use std::collections::HashMap;

use uuid::Uuid;

use crate::persistence::{AiRunAttemptRecord, AiRunCheckpointRetentionProjection, AiRunRecord};

/// The last lease generation of a run, and the attempt the run still names.
#[derive(Clone, Copy, Debug)]
pub(in crate::orm_session_retention) struct RunFence {
    lease_generation: i64,
    attempt_id: Option<Uuid>,
}

impl From<&AiRunRecord> for RunFence {
    fn from(run: &AiRunRecord) -> Self {
        Self {
            lease_generation: run.lease_generation,
            attempt_id: run.attempt_id,
        }
    }
}

/// Whether an attempt of the checkpoint's run wrote the checkpoint.
///
/// `attempts` holds the attempt rows that could be read. A row that could not
/// be read may be hidden by a row policy, so only a checkpoint of the run's
/// last generation is accepted without one: when the run itself names the
/// attempt, or when `filtering_excluded` says that no row can be hidden.
pub(in crate::orm_session_retention) fn checkpoint_fits_attempt(
    checkpoint: &AiRunCheckpointRetentionProjection,
    run: RunFence,
    attempts: &HashMap<Uuid, AiRunAttemptRecord>,
    filtering_excluded: bool,
) -> bool {
    if checkpoint.lease_generation > run.lease_generation {
        return false;
    }
    match attempts.get(&checkpoint.attempt_id) {
        Some(attempt) => {
            attempt.run_id == checkpoint.run_id
                && attempt.lease_generation == checkpoint.lease_generation
        }
        None => {
            checkpoint.lease_generation == run.lease_generation
                && (run.attempt_id == Some(checkpoint.attempt_id) || filtering_excluded)
        }
    }
}
