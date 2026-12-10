//! Hierarchical, project-neutral AI rule narrowing contracts.

mod constraints;
mod graphql;
mod policy;
mod resolution;
mod usage;

#[cfg(test)]
mod tests;

pub use constraints::{
    AiRuleApprovalRequirement, AiRuleBudgetCeilings, AiRuleConstraints, AiRuleDeploymentLimits,
    AiRuleProviderCapability,
};
pub use graphql::{
    AiRuleBudgetInput, AiRuleClassificationInput, AiRuleMutationRoot, AiRulePolicyService,
    AiRulePolicyView, AiRuleQueryRoot, AiRuleToolMaturityInput, SetAiRulePolicyInput,
};
pub use policy::{AiRuleAccessPolicy, AiRuleAction, AiRuleHierarchyResolver};
pub use resolution::{AiAgentRuleResolution, AiAppliedRuleLayer, AiResolvedRuleSet};
pub use usage::AiRuleRunUsage;

pub(crate) use resolution::validate_rule_scope;
