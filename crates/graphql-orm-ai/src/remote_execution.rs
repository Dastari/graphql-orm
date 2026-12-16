//! Short-lived delegated authority for private remote GraphQL execution.

mod adapter;
mod authority;
mod capability;
mod delegation;
mod policy;
mod validation;

#[cfg(test)]
mod tests_authority;
#[cfg(test)]
mod tests_authority_outage;
#[cfg(test)]
mod tests_delegation;
#[cfg(test)]
mod tests_mutations;
#[cfg(test)]
mod tests_support;

pub use adapter::AiRemoteAuthenticatedGraphqlAdapter;
pub use authority::{
    AiRemoteGraphqlAuthority, AiRemoteGraphqlAuthorityIssuer, AiRemoteGraphqlTransport,
};
pub use capability::{AiRemoteGraphqlCapabilityBinding, AiRemoteGraphqlCapabilityKind};
pub use delegation::AiRemoteGraphqlDelegationRequest;
pub use policy::{AiRemoteGraphqlExecutionLimits, AiRemoteGraphqlOperationPolicy};
