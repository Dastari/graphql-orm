//! Bounded top-level coordination for sequential supervised mutations.

mod boundaries;
mod completion;
mod coordinator;
mod execution;
mod heartbeat;
mod lifecycle;
mod mutations;
mod native;
mod plan;
mod replan;
mod types;

#[cfg(test)]
mod tests_guards_and_refusals;
#[cfg(test)]
mod tests_heartbeats_and_planning;
#[cfg(test)]
mod tests_lifecycle;
#[cfg(test)]
mod tests_support;

pub use boundaries::{
    AiAgentAutomaticMutationExecutor, AiAgentSupervisedApprovalStager,
    AiAgentSupervisedCheckpointControl, AiAgentSupervisedResumeExecutor,
};
pub use coordinator::AiSupervisedAgentCoordinator;
pub use plan::{AiSupervisedAgentTurnPlan, AiSupervisedAgentTurnPlanner};
pub use types::{
    AiAdoptedClassifiedMutationBatch, AiSupervisedAgentCoordinatorLimits,
    AiSupervisedAgentRunOutcome, AiSupervisedApprovalWait,
};
