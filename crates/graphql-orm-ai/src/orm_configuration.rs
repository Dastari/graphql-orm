//! ORM-backed GraphQL-managed AI configuration service.

mod audit;
mod budget_policies;
mod budget_reclamation;
mod policies;
mod provider_profile_policy;
mod provider_profiles;
mod secret_cleanup;
mod service;
mod types;

#[cfg(all(test, feature = "sqlite"))]
#[path = "orm_configuration_provider_profile_tests.rs"]
mod provider_profile_tests;
#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub use service::OrmAiConfigurationService;
pub use types::{
    AiBudgetPolicyManagementLimits, AiBudgetReclamationLimits, AiPendingSecretCleanup,
    AiPendingSecretCleanupPage, AiProviderProfileEndpointIssue,
};

pub(crate) use audit::{AuditFact, insert_audit, scope_key, validate_scope};
pub(crate) use budget_policies::{budget_policy_view, normalize_and_validate_budget_policy_input};
