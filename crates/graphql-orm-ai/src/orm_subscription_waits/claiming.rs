//! Worker claiming, quarantine and failure rotation of durable waits.

mod attempt;
mod candidates;
mod claim_next;
mod failure_episodes;
mod failure_rotation;
mod quarantine;

#[cfg(test)]
pub(super) use candidates::{CandidateScan, candidate_scans};
pub(super) use failure_episodes::WaiterFailureState;
