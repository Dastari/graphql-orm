use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use secrecy::SecretString;

use super::endpoints::AiProviderKindInput;
use super::inputs::{
    ReclaimAiBudgetReservationInput, RemoveAiProviderCredentialInput,
    SetAiContentProtectionPolicyInput, SetAiProviderCredentialInput, SetAiRetentionPolicyInput,
    UpsertAiBudgetPolicyInput, UpsertAiProviderProfileInput,
};
use super::service::AiConfigurationService;
use super::views::{
    AiBudgetPolicyView, AiBudgetReservationCapacityView, AiBudgetScopeCapacityView,
    AiContentProtectionPolicyView, AiProviderProfileView, AiRetentionPolicyView,
};
use crate::{
    AiError, AiPricingCatalogService, AiPricingPolicyView, AiScopeInput, CreateAiPricingPolicyInput,
};

/// Composable redacted configuration query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiConfigurationQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiConfigurationQueryRoot {
    /// Lists bounded redacted provider profiles.
    async fn ai_provider_profiles(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiProviderProfileView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let profiles = configuration_service(context)?
            .provider_profiles(&principal, scope.into())
            .await
            .map_err(extend)?;
        if profiles.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "configuration service returned an unbounded profile list".to_owned(),
            )
            .extend());
        }
        Ok(profiles)
    }

    /// Loads redacted scope content-protection readiness.
    async fn ai_content_protection_policy(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Option<AiContentProtectionPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .content_protection_policy(&principal, scope.into())
            .await
            .map_err(extend)
    }

    /// Loads redacted scope retention and purge settings.
    async fn ai_retention_policy(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Option<AiRetentionPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .retention_policy(&principal, scope.into())
            .await
            .map_err(extend)
    }

    /// Lists bounded redacted budget policies for one exact scope.
    async fn ai_budget_policies(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiBudgetPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let policies = configuration_service(context)?
            .budget_policies(&principal, scope.into())
            .await
            .map_err(extend)?;
        if policies.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "configuration service returned an unbounded budget-policy list".to_owned(),
            )
            .extend());
        }
        Ok(policies)
    }

    /// Reports bounded budget capacity and stranded reservations for a scope.
    ///
    /// Reserved capacity counts against the ceiling exactly like committed
    /// usage, so a host should alarm on a rising unreconciled reservation
    /// count before it becomes a refusal to serve.
    async fn ai_budget_scope_capacity(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<AiBudgetScopeCapacityView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .budget_scope_capacity(&principal, scope.into())
            .await
            .map_err(extend)
    }

    /// Lists bounded immutable pricing versions for one exact route.
    async fn ai_pricing_policies(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        provider_kind: AiProviderKindInput,
        provider_model: String,
    ) -> async_graphql::Result<Vec<AiPricingPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let policies = pricing_catalog_service(context)?
            .pricing_policies(&principal, scope.into(), provider_kind, provider_model)
            .await
            .map_err(extend)?;
        if policies.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "pricing catalog returned an unbounded version list".to_owned(),
            )
            .extend());
        }
        Ok(policies)
    }
}

/// Composable configuration mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiConfigurationMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiConfigurationMutationRoot {
    /// Creates or CAS-updates a provider profile.
    async fn upsert_ai_provider_profile(
        &self,
        context: &Context<'_>,
        input: UpsertAiProviderProfileInput,
    ) -> async_graphql::Result<AiProviderProfileView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .upsert_provider_profile(&principal, input)
            .await
            .map_err(extend)
    }

    /// Stores or rotates a provider credential; no secret value/reference is
    /// returned.
    ///
    /// Hosts must not enable `async_graphql::extensions::OpenTelemetry` on
    /// schemas composing this root without scrubbing `graphql.variables` and
    /// `graphql.source`, because that upstream extension records raw request
    /// variables in span attributes before redaction.
    async fn set_ai_provider_credential(
        &self,
        context: &Context<'_>,
        input: SetAiProviderCredentialInput,
    ) -> async_graphql::Result<AiProviderProfileView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let credential = SecretString::from(input.credential);
        configuration_service(context)?
            .set_provider_credential(
                &principal,
                input.profile_id,
                credential,
                input.expected_version,
            )
            .await
            .map_err(extend)
    }

    /// Removes/revokes a provider credential.
    async fn remove_ai_provider_credential(
        &self,
        context: &Context<'_>,
        input: RemoveAiProviderCredentialInput,
    ) -> async_graphql::Result<AiProviderProfileView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .remove_provider_credential(&principal, input)
            .await
            .map_err(extend)
    }

    /// Sets required per-scope content protection.
    async fn set_ai_content_protection_policy(
        &self,
        context: &Context<'_>,
        input: SetAiContentProtectionPolicyInput,
    ) -> async_graphql::Result<AiContentProtectionPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .set_content_protection_policy(&principal, input)
            .await
            .map_err(extend)
    }

    /// Sets required per-scope retention and purge settings.
    async fn set_ai_retention_policy(
        &self,
        context: &Context<'_>,
        input: SetAiRetentionPolicyInput,
    ) -> async_graphql::Result<AiRetentionPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .set_retention_policy(&principal, input)
            .await
            .map_err(extend)
    }

    /// Creates or CAS-updates a budget policy.
    async fn upsert_ai_budget_policy(
        &self,
        context: &Context<'_>,
        input: UpsertAiBudgetPolicyInput,
    ) -> async_graphql::Result<AiBudgetPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .upsert_budget_policy(&principal, input)
            .await
            .map_err(extend)
    }

    /// Resolves one expired stranded budget reservation.
    ///
    /// The reserved amounts are committed as authoritative usage. That can
    /// over-count and never under-counts, and it does not create headroom: the
    /// reserved column falls by exactly the amount the committed column rises.
    /// It exists so held capacity is accountable and reportable instead of
    /// permanently unreachable.
    async fn reclaim_ai_budget_reservation(
        &self,
        context: &Context<'_>,
        input: ReclaimAiBudgetReservationInput,
    ) -> async_graphql::Result<AiBudgetReservationCapacityView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .reclaim_budget_reservation(&principal, input)
            .await
            .map_err(extend)
    }

    /// Appends one immediately effective immutable pricing version.
    async fn create_ai_pricing_policy(
        &self,
        context: &Context<'_>,
        input: CreateAiPricingPolicyInput,
    ) -> async_graphql::Result<AiPricingPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        pricing_catalog_service(context)?
            .create_pricing_policy(&principal, input)
            .await
            .map_err(extend)
    }
}

fn configuration_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiConfigurationService>> {
    context
        .data_opt::<Arc<dyn AiConfigurationService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI configuration service is missing".to_owned()).extend()
        })
}

fn pricing_catalog_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiPricingCatalogService>> {
    context
        .data_opt::<Arc<dyn AiPricingCatalogService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI pricing catalog service is missing".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
