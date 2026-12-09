//! Worker claiming, candidate ordering, quarantine, and failure rotation for
//! durable subscription waits.

mod attempt;
mod candidates;
mod claim_next;
mod failure_episodes;
mod failure_rotation;
mod quarantine;

pub(super) use failure_episodes::WaiterFailureState;
