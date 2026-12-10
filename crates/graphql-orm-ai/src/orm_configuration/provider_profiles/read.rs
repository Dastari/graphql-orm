//! Provider-profile reads and configurable endpoint diagnostics.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::super::audit::scope_key;
use super::super::provider_profile_policy::{
    CONFIGURABLE_PROFILE_ENDPOINT_KINDS, profile_endpoint_path_contract, provider_view,
};
use super::super::service::OrmAiConfigurationService;
use super::super::types::AiProviderProfileEndpointIssue;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction};
use crate::persistence::{AiProviderProfileRecord, AiProviderProfileRecordWhereInput};
use crate::{
    AiConfigurationAction, AiError, AiProviderEndpointPathError, AiProviderProfileView, AiScope,
};

impl OrmAiConfigurationService {
    /// Lists saved profiles with invalid configurable endpoints in one exact scope.
    ///
    /// Requires the host's provider-profile read authority. Includes disabled
    /// profiles. The result contains only profile IDs and content-free reasons
    /// for malformed endpoints or paths that fail the adapter's contract.
    /// It does not evaluate deployment endpoint policy or credential readiness.
    ///
    /// # Errors
    ///
    /// Returns an access, bounded-read, or persistence error if the profiles
    /// cannot be read.
    pub async fn provider_profile_endpoint_issues(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiProviderProfileEndpointIssue>, AiError> {
        let profiles = self.read_provider_profiles(principal, &scope).await?;
        let mut issues = Vec::new();
        for row in profiles {
            let Some(kind) = CONFIGURABLE_PROFILE_ENDPOINT_KINDS
                .into_iter()
                .find(|kind| kind.as_str() == row.provider_kind)
            else {
                continue;
            };
            let contract = profile_endpoint_path_contract(kind)?;
            let url = row
                .base_url
                .as_deref()
                .and_then(|value| crate::configuration::parse_provider_endpoint(value).ok());
            let reason = match url {
                Some(url) => contract.validate(&url).err(),
                None => Some(AiProviderEndpointPathError::MalformedEndpoint),
            };
            if let Some(reason) = reason {
                issues.push(AiProviderProfileEndpointIssue { id: row.id, reason });
            }
        }
        Ok(issues)
    }

    pub(in super::super) async fn provider_profiles_impl(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiProviderProfileView>, AiError> {
        self.read_provider_profiles(principal, &scope)
            .await?
            .iter()
            .map(provider_view)
            .collect()
    }

    async fn read_provider_profiles(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<Vec<AiProviderProfileRecord>, AiError> {
        self.require_access(
            principal,
            scope,
            AiConfigurationAction::ReadProviderProfiles,
        )
        .await?;
        let scope_key = scope_key(scope);
        let rows = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderProfileRecord>()
                        .filter(AiProviderProfileRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(scope_key),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(101)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        if rows.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "provider profile scope exceeds the bounded limit".to_owned(),
            ));
        }
        Ok(rows)
    }

    pub(super) async fn profile(&self, id: Uuid) -> Result<AiProviderProfileRecord, AiError> {
        AiProviderProfileRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)
    }
}
