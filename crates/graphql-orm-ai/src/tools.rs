//! Runtime registration and current-principal policy for canonical AI tools.

mod authorization;
mod capabilities;
mod catalog;
mod registration;
mod target_policy;
mod validation;

#[cfg(test)]
mod tests;

pub(crate) use authorization::canonical_json_digest;
pub use authorization::{
    AiGeneratedGraphqlAuthorizationPolicy, AiToolAuthorizationDecision, AiToolAuthorizationPolicy,
    AiToolPolicyBinding, AiToolPolicySet, DenyAllAiToolAuthorizationPolicy,
};
pub use catalog::AiToolCatalog;
pub use target_policy::{AiGeneratedGraphqlTargetPolicyBinding, AiGeneratedGraphqlTargetPolicySet};
