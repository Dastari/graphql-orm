//! Bounded proof-oriented sequencing for multi-turn provider/tool loops.

mod checkpoint;
mod continuation;
mod guard;
mod stateless;
mod task_context;

#[cfg(test)]
mod tests;

pub use continuation::AiAgentContinuation;
pub use guard::{AiAgentLoopGuard, AiAgentLoopLimits, AiAgentLoopTurn};
pub use task_context::{AiAgentContinuationTaskContextState, AiPreparedTaskContinuationContext};
