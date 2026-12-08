use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use crate::AiScope;

/// Administrative configuration action evaluated by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiConfigurationAction {
    /// Read redacted provider configuration.
    ReadProviderProfiles,
    /// Create or alter provider routing/endpoint metadata.
    ///
    /// On its own this does not permit changing the provider kind or endpoint
    /// of a profile that has a credential attached, because those fields
    /// decide where the credential is sent. That change also requires
    /// [`Self::ManageProviderCredentials`] for the same scope.
    ManageProviderProfiles,
    /// Store, rotate, or remove provider credentials, and change the provider
    /// kind or endpoint of a profile that has a credential attached.
    ManageProviderCredentials,
    /// Read content-protection readiness.
    ReadContentProtection,
    /// Change content-protection mode or key policy.
    ManageContentProtection,
    /// Read scope retention and purge settings.
    ReadRetention,
    /// Change scope retention and purge settings.
    ManageRetention,
    /// Read redacted budget policies.
    ReadBudgetPolicies,
    /// Create, alter, enable, or disable budget policies.
    ManageBudgetPolicies,
    /// Resolve a stranded budget reservation whose capacity can otherwise
    /// never leave the reserved column.
    ///
    /// This is deliberately separate from [`Self::ManageBudgetPolicies`]. It
    /// does not change a ceiling; it converts held capacity into an
    /// authoritative usage fact for one exact reservation. A host that does
    /// not recognize this action must return `false` and keep the surface
    /// closed.
    ManageBudgetReclamation,
    /// Read immutable provider/model pricing versions.
    ReadPricingCatalog,
    /// Append immutable provider/model pricing versions.
    ManagePricingCatalog,
}

/// Host-owned administrative authorization for GraphQL-managed AI settings.
/// Scope naming and wildcard semantics remain entirely in the host policy.
#[async_trait]
pub trait AiConfigurationAccessPolicy: Send + Sync {
    /// Returns whether the current principal may perform the exact action in
    /// the exact scope. Implementations must fail closed on dependency errors.
    async fn can_configure(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiConfigurationAction,
    ) -> bool;
}
