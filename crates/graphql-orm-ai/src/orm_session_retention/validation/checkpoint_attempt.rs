//! Checks that a run checkpoint was written by an attempt of its own run.
//!
//! Each claim of a run and each restore raises the run's lease generation,
//! while a checkpoint keeps the generation it was written under. A checkpoint
//! is therefore checked against its own attempt: attempts are append-only, are
//! never purged, and carry each generation of a run only once. Nothing here
//! decides whether a lease is live.

use std::collections::HashMap;

use uuid::Uuid;

use crate::persistence::{
    AiRunAttemptOutcomeRecord, AiRunAttemptRecord, AiRunCheckpointRetentionProjection,
};

/// How many seconds the stored `created_at` of a row can be ahead of the second
/// in which it was written.
///
/// The service clock cuts the fraction off. SQLite's default `unixepoch()` does
/// so as well, but PostgreSQL's `EXTRACT(EPOCH FROM NOW())::bigint` rounds to
/// the nearest second. A time less than one second after `s` is stored as at
/// most `s + 1`, so one second covers the rounding and no less does.
const STAMPED_AHEAD_SECONDS: i64 = if cfg!(feature = "postgres") { 1 } else { 0 };

/// Whether the stored time of a checkpoint is one that a write before the end
/// of its attempt can have.
///
/// This is a plausibility check on the time alone and not what ties a
/// checkpoint to its attempt: that is the run, the attempt and the generation,
/// which the write under the live lease recorded. At the one time that this
/// accepts beyond the end, a late write and a timely one are stored alike, so
/// nothing in the row could tell them apart. Every later time is refused.
pub(in crate::orm_session_retention) fn stamped_by_end_of_attempt(
    checkpoint: &AiRunCheckpointRetentionProjection,
    outcome: &AiRunAttemptOutcomeRecord,
) -> bool {
    checkpoint.created_at <= outcome.finished_at.saturating_add(STAMPED_AHEAD_SECONDS)
}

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
