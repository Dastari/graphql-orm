//! Runtime registration and current-principal policy for canonical AI tools.

mod authorization;
mod catalog;
mod policy;
mod projection;
mod registration;
mod target_policy;
mod validation;

#[cfg(test)]
mod tests;

pub(crate) use authorization::canonical_json_digest;
pub use authorization::{
    AiGeneratedGraphqlAuthorizationPolicy, AiToolAuthorizationDecision, AiToolAuthorizationPolicy,
    DenyAllAiToolAuthorizationPolicy,
};
pub use catalog::AiToolCatalog;
pub use policy::{AiToolPolicyBinding, AiToolPolicySet};
pub use target_policy::{AiGeneratedGraphqlTargetPolicyBinding, AiGeneratedGraphqlTargetPolicySet};
