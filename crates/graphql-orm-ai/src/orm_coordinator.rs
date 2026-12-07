//! Fenced top-level coordination for bounded read-only provider/tool loops.

mod adoption;
mod boundaries;
mod checkpoints;
mod completion;
mod coordinator;
mod dynamic_tools;
mod execution;
mod heartbeat;
mod plan;
mod tool_batch;
mod types;

#[cfg(all(test, feature = "sqlite"))]
mod tests_chat_and_refusals;
#[cfg(all(test, feature = "sqlite"))]
mod tests_retained_sessions;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;
#[cfg(all(test, feature = "sqlite"))]
mod tests_tools_and_checkpoints;

pub use boundaries::{
    AiAgentProviderOutputWriter, AiAgentProviderTurnExecutor, AiAgentReadOnlyToolExecutor,
    AiAgentRuleResolver, AiAgentRunControl,
};
pub use checkpoints::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedReadOnlyToolBatch, AiAgentCheckpointAdopter,
    AiAgentCheckpointWriter,
};
pub use coordinator::AiReadOnlyAgentCoordinator;
pub(crate) use plan::brokered_static_tools_follow_rules;
pub use plan::{AiReadOnlyAgentTurnPlan, AiReadOnlyAgentTurnPlanner};
pub use types::{
    AiAgentRecoveryPhase, AiProviderSessionDeferralReason, AiReadOnlyAgentCoordinatorLimits,
    AiReadOnlyAgentRunOutcome,
};
