//! Fenced top-level coordination for bounded read-only provider/tool loops.

mod admission;
mod boundaries;
mod checkpoints;
mod coordinator;
mod dynamic_tools;
mod execution;
mod heartbeat;
mod lifecycle;
mod plan;
mod types;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

#[cfg(all(test, feature = "sqlite"))]
pub(crate) use heartbeat::{ProviderTurnFailure, classify_provider_turn_failure};

pub(crate) use admission::{adoption_failure_code, apply_subscription_admission};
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
