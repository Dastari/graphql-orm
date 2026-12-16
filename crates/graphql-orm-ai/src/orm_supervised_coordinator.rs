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
#[cfg(test)]
mod tests_temporary_failures;

#[cfg(all(test, feature = "sqlite"))]
pub(crate) use completion::{SupervisedProviderTurnFailure, classify_supervised_turn_failure};

// Private imports consumed by the existing `native` submodule (`use super::*;`).
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::{
    AiAgentRuleResolver, AiAgentRunControl, AiApplicationToolCallContext, AiError,
    AiProviderCallPlan, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
    OrmAiApplicationToolCallService, OrmAiConsequentialToolCallService,
    OrmAiCoordinatorCheckpointService,
};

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
