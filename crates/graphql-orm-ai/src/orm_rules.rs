//! ORM-backed GraphQL management and runtime resolution of hierarchical rules.

mod current_resolver;
mod service;
mod storage;
mod support;

#[cfg(test)]
mod tests;

pub use current_resolver::{
    AiCurrentRuleResolverLimits, DeploymentAiCurrentRuleResolver, OrmAiCurrentRuleResolver,
};
pub use service::OrmAiRulePolicyService;
