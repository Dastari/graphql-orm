//! Trusted host provisioning of deployment-owned budget policies.
//!
//! `OrmAiBudgetService::reserve` denies without an applicable policy, and the
//! only interactive writer requires a recent-MFA principal. A host provisions
//! its deployment default (for example from an operator configuration file)
//! through this separate, Rust-only type. It is never exposed through GraphQL
//! and never reachable from [`crate::OrmAiConfigurationService`].

mod actor;
mod ensure;
mod identity;
#[cfg(test)]
mod tests;
mod types;

pub use actor::AiDeploymentActor;
pub(crate) use actor::valid_deployment_actor;
pub(crate) use identity::deployment_budget_policy_id;
pub(crate) use types::DEPLOYMENT_BUDGET_POLICY_REASON;
pub use types::{
    AI_DEPLOYMENT_ACTOR_KIND, AI_DEPLOYMENT_BUDGET_POLICY_ACTION, AiDeploymentBudgetPolicy,
    AiDeploymentBudgetPolicyOutcome, OrmAiBudgetPolicyProvisioner,
};
