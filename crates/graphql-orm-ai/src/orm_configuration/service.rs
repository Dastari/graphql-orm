//! Core `OrmAiConfigurationService` type, constructors, guards, and trait dispatch.

use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, RecentMfaPolicy};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use secrecy::SecretString;
use uuid::Uuid;

use super::audit::validate_scope;
use super::budget_capacity::budget_scope_capacity;
use super::budget_policies::{budget_policies, upsert_budget_policy};
use super::budget_reclamation::reclaim_budget_reservation;
use super::content_protection::{content_protection_policy, set_content_protection_policy};
use super::credentials::{remove_provider_credential, set_provider_credential};
use super::provider_profiles::{provider_profiles, upsert_provider_profile};
use super::retention::{retention_policy, set_retention_policy};
use super::types::{AiBudgetPolicyManagementLimits, AiBudgetReclamationLimits};
use crate::AiOrmBackend;
use crate::orm_support::map_orm;
use crate::persistence::AiProviderProfileRecord;
use crate::{
    AiBudgetPolicyView, AiBudgetReservationCapacityView, AiBudgetScopeCapacityView,
    AiConfigurationAccessPolicy, AiConfigurationAction, AiConfigurationService,
    AiContentProtectionPolicyView, AiError, AiProviderEndpointPolicy, AiProviderProfileView,
    AiRetentionPolicyView, AiScope, AiSecretStore, ReclaimAiBudgetReservationInput,
    RemoveAiProviderCredentialInput, SetAiContentProtectionPolicyInput, SetAiRetentionPolicyInput,
    UpsertAiBudgetPolicyInput, UpsertAiProviderProfileInput,
};

/// Durable configuration backend using generated ORM APIs and a compensating
/// secret-reference saga. Secret plaintext never enters an ORM input.
#[derive(Clone)]
pub struct OrmAiConfigurationService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiConfigurationAccessPolicy>,
    pub(super) endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
    recent_mfa_policy: RecentMfaPolicy,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) secret_store: Arc<dyn AiSecretStore>,
    pub(super) budget_policy_limits: Option<AiBudgetPolicyManagementLimits>,
    pub(super) budget_reclamation_limits: Option<AiBudgetReclamationLimits>,
}

impl OrmAiConfigurationService {
    /// Creates a fail-closed configuration service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiConfigurationAccessPolicy>,
        endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
        recent_mfa_policy: RecentMfaPolicy,
        clock: Arc<dyn Clock>,
        secret_store: Arc<dyn AiSecretStore>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            access_policy,
            endpoint_policy,
            recent_mfa_policy,
            clock,
            secret_store,
            budget_policy_limits: None,
            budget_reclamation_limits: None,
        }
    }

    /// Enables GraphQL budget-policy management under deployment hard bounds.
    ///
    /// Without this explicit opt-in, budget-policy reads remain independently
    /// authorized but mutations fail closed as invalid configuration.
    pub fn with_budget_policy_management(mut self, limits: AiBudgetPolicyManagementLimits) -> Self {
        self.budget_policy_limits = Some(limits);
        self
    }

    /// Enables privileged reclamation of stranded budget reservations under
    /// deployment hard bounds.
    ///
    /// Without this explicit opt-in, capacity reporting still works and every
    /// reservation reports `reclaimable: false`, while the mutation fails
    /// closed as invalid configuration. Enabling it does not authorize anyone:
    /// the host still decides
    /// [`AiConfigurationAction::ManageBudgetReclamation`] per exact scope.
    pub fn with_budget_reservation_reclamation(
        mut self,
        limits: AiBudgetReclamationLimits,
    ) -> Self {
        self.budget_reclamation_limits = Some(limits);
        self
    }

    /// Returns the underlying ORM database handle for host schema wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    pub(super) async fn require_access(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiConfigurationAction,
    ) -> Result<(), AiError> {
        validate_scope(scope)?;
        if self
            .access_policy
            .can_configure(principal, scope, action)
            .await
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    pub(super) fn require_recent_mfa(&self, principal: &AuthPrincipal) -> Result<(), AiError> {
        let user = principal.as_user().ok_or(AiError::RecentMfaRequired)?;
        self.recent_mfa_policy
            .evaluate(user, self.clock.as_ref())
            .map_err(|_| AiError::RecentMfaRequired)
    }

    pub(super) async fn profile(&self, id: Uuid) -> Result<AiProviderProfileRecord, AiError> {
        AiProviderProfileRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)
    }
}

#[async_trait]
impl AiConfigurationService for OrmAiConfigurationService {
    async fn provider_profiles(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiProviderProfileView>, AiError> {
        provider_profiles(self, principal, scope).await
    }

    async fn content_protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiContentProtectionPolicyView>, AiError> {
        content_protection_policy(self, principal, scope).await
    }

    async fn retention_policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiRetentionPolicyView>, AiError> {
        retention_policy(self, principal, scope).await
    }

    async fn budget_policies(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiBudgetPolicyView>, AiError> {
        budget_policies(self, principal, scope).await
    }

    async fn upsert_provider_profile(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiProviderProfileInput,
    ) -> Result<AiProviderProfileView, AiError> {
        upsert_provider_profile(self, principal, input).await
    }

    async fn set_provider_credential(
        &self,
        principal: &AuthPrincipal,
        profile_id: Uuid,
        credential: SecretString,
        expected_version: i64,
    ) -> Result<AiProviderProfileView, AiError> {
        set_provider_credential(self, principal, profile_id, credential, expected_version).await
    }

    async fn remove_provider_credential(
        &self,
        principal: &AuthPrincipal,
        input: RemoveAiProviderCredentialInput,
    ) -> Result<AiProviderProfileView, AiError> {
        remove_provider_credential(self, principal, input).await
    }

    async fn set_content_protection_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiContentProtectionPolicyInput,
    ) -> Result<AiContentProtectionPolicyView, AiError> {
        set_content_protection_policy(self, principal, input).await
    }

    async fn set_retention_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiRetentionPolicyInput,
    ) -> Result<AiRetentionPolicyView, AiError> {
        set_retention_policy(self, principal, input).await
    }

    async fn upsert_budget_policy(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiBudgetPolicyInput,
    ) -> Result<AiBudgetPolicyView, AiError> {
        upsert_budget_policy(self, principal, input).await
    }

    async fn budget_scope_capacity(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<AiBudgetScopeCapacityView, AiError> {
        budget_scope_capacity(self, principal, scope).await
    }

    async fn reclaim_budget_reservation(
        &self,
        principal: &AuthPrincipal,
        input: ReclaimAiBudgetReservationInput,
    ) -> Result<AiBudgetReservationCapacityView, AiError> {
        reclaim_budget_reservation(self, principal, input).await
    }
}
