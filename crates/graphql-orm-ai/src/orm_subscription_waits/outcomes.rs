//! Outcomes, cursor advancement and closure of claimed waits.

mod close;
mod overdue;
mod persist;
mod queue;
mod release;

pub(super) use queue::{OutcomeQueueError, refusal_close_reason};
