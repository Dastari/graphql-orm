//! ORM-backed GraphQL-managed AI configuration service.

mod audit;
mod budget_capacity;
mod budget_policies;
mod budget_reclamation;
mod content_protection;
mod credentials;
mod provider_profile_policy;
mod provider_profiles;
mod retention;
mod secret_cleanup;
mod service;
mod types;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

#[cfg(all(test, feature = "sqlite"))]
#[path = "orm_configuration_provider_profile_tests.rs"]
mod provider_profile_tests;

pub(crate) use audit::{AuditFact, insert_audit, scope_key, validate_scope};
pub(crate) use budget_policies::{budget_policy_view, normalize_and_validate_budget_policy_input};
#[cfg(all(test, feature = "sqlite"))]
use provider_profiles::update_reason_code;
pub use service::OrmAiConfigurationService;
pub use types::{
    AiBudgetPolicyManagementLimits, AiBudgetReclamationLimits, AiPendingSecretCleanup,
    AiPendingSecretCleanupPage, AiProviderProfileEndpointIssue,
};
