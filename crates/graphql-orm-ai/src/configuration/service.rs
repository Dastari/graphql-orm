use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use secrecy::SecretString;
use uuid::Uuid;

#[cfg(doc)]
use super::access::AiConfigurationAction;
use super::inputs::{
    ReclaimAiBudgetReservationInput, RemoveAiProviderCredentialInput,
    SetAiContentProtectionPolicyInput, SetAiRetentionPolicyInput, UpsertAiBudgetPolicyInput,
    UpsertAiProviderProfileInput,
};
use super::views::{
    AiBudgetPolicyView, AiBudgetReservationCapacityView, AiBudgetScopeCapacityView,
    AiContentProtectionPolicyView, AiProviderProfileView, AiRetentionPolicyView,
};
use crate::{AiError, AiScope};

/// Authenticated configuration backend.
///
/// Implementations must enforce administrative authorization and scope/tenant
/// isolation for every method. Mutations must use CAS, append a redacted audit
/// event, and require current recent MFA for credential, content-protection,
/// retention, and budget-policy changes. A failed audit append fails the
/// mutation.
#[async_trait]
pub trait AiConfigurationService: Send + Sync {
    /// Lists at most 100 visible redacted profiles for a scope.
    async fn provider_profiles(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiProviderProfileView>, AiError>;

    /// Loads the redacted content-protection state for a visible scope.
    async fn content_protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiContentProtectionPolicyView>, AiError>;

    /// Loads the redacted retention state for a visible scope.
    async fn retention_policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiRetentionPolicyView>, AiError>;

    /// Lists at most 100 redacted budget policies for one exact scope.
    async fn budget_policies(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiBudgetPolicyView>, AiError>;

    /// Creates or CAS-updates a provider profile and audits the change.
    ///
    /// Requires [`AiConfigurationAction::ManageProviderProfiles`]. An update
    /// that changes the provider kind or normalized endpoint of a profile with
    /// an attached credential must also require
    /// [`AiConfigurationAction::ManageProviderCredentials`] for the profile's
    /// scope and keep the credential only when both are granted.
    ///
    /// # Errors
    ///
    /// Implementations return [`AiError::Forbidden`] when either required
    /// action is denied, [`AiError::RecentMfaRequired`] without current MFA,
    /// [`AiError::Conflict`] for a stale version or scope mismatch, and
    /// [`AiError::InvalidInput`] for invalid profile data.
    async fn upsert_provider_profile(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiProviderProfileInput,
    ) -> Result<AiProviderProfileView, AiError>;

    /// Stores/rotates a credential through [`crate::AiSecretStore`], updates
    /// only its reference transactionally, and audits without the reference.
    async fn set_provider_credential(
        &self,
        principal: &AuthPrincipal,
        profile_id: Uuid,
        credential: SecretString,
        expected_version: i64,
    ) -> Result<AiProviderProfileView, AiError>;

    /// Removes/revokes a credential reference and audits the change.
    async fn remove_provider_credential(
        &self,
        principal: &AuthPrincipal,
        input: RemoveAiProviderCredentialInput,
    ) -> Result<AiProviderProfileView, AiError>;

    /// Creates or CAS-updates required scope content protection.
    async fn set_content_protection_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiContentProtectionPolicyInput,
    ) -> Result<AiContentProtectionPolicyView, AiError>;

    /// Creates or CAS-updates required scope retention and purge settings.
    async fn set_retention_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiRetentionPolicyInput,
    ) -> Result<AiRetentionPolicyView, AiError>;

    /// Creates or CAS-updates a budget policy and appends a redacted audit in
    /// the same transaction.
    async fn upsert_budget_policy(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiBudgetPolicyInput,
    ) -> Result<AiBudgetPolicyView, AiError>;

    /// Reports bounded reserved/committed capacity and stranded reservations
    /// for one exact scope.
    ///
    /// The default implementation fails closed so an existing backend does not
    /// gain a budget-observability surface implicitly.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the backend implements
    /// the surface; implementations return [`AiError::Forbidden`] for a denied
    /// read and a safe library error for persistence failure.
    async fn budget_scope_capacity(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
    ) -> Result<AiBudgetScopeCapacityView, AiError> {
        Err(AiError::InvalidConfiguration(
            "budget capacity reporting is not implemented by this service".to_owned(),
        ))
    }

    /// Resolves one expired stranded reservation by committing the capacity it
    /// already holds as authoritative usage, and audits the decision.
    ///
    /// This never proves that the provider was not reached. It commits the
    /// held estimate, which can only over-count, so that capacity stops being
    /// unreachable. The default implementation fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the backend implements
    /// and the deployment enables the surface, [`AiError::RecentMfaRequired`]
    /// without current recent MFA, [`AiError::Forbidden`] for a denied action,
    /// [`AiError::NotFound`] for an unknown reservation or one outside the
    /// exact scope, and [`AiError::Conflict`] when the reservation is already
    /// resolved, has not expired long enough, still has an active run, or
    /// fails its CAS.
    async fn reclaim_budget_reservation(
        &self,
        _principal: &AuthPrincipal,
        _input: ReclaimAiBudgetReservationInput,
    ) -> Result<AiBudgetReservationCapacityView, AiError> {
        Err(AiError::InvalidConfiguration(
            "budget reservation reclamation is not implemented by this service".to_owned(),
        ))
    }
}
