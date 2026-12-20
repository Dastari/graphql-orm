//! Provider-profile listing, endpoint issue audits, and upsert mutations.

use agql_auth::AuthPrincipal;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;

use super::audit::{AuditFact, insert_audit, scope_key};
use super::provider_profile_policy::{
    CONFIGURABLE_PROFILE_ENDPOINT_KINDS, normalize_endpoint, profile_endpoint_path_contract,
    provider_data_policy, provider_view,
};
use super::service::OrmAiConfigurationService;
use super::types::AiProviderProfileEndpointIssue;
use super::{SCOPE_ROW_BOUND, ScopeReadError};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, principal_kind};
use crate::persistence::{
    AiProviderProfileRecord, AiProviderProfileRecordWhereInput, CreateAiProviderProfileRecordInput,
    UpdateAiProviderProfileRecordInput,
};
use crate::{
    AiConfigurationAction, AiError, AiOrmBackend, AiProviderEndpointPathError, AiProviderKindInput,
    AiProviderProfileView, AiScope, UpsertAiProviderProfileInput,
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
        read_provider_rows(&self.database, scope)
            .await
            .map_err(Into::into)
    }
}

pub(super) async fn read_provider_rows(
    database: &Database<AiOrmBackend>,
    scope: &AiScope,
) -> Result<Vec<AiProviderProfileRecord>, ScopeReadError> {
    let scope_key = scope_key(scope);
    let rows = database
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
                    .internal_limit(SCOPE_ROW_BOUND + 1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .map_err(|error| ScopeReadError::Failed(map_transaction(error)))?;
    if rows.len() > SCOPE_ROW_BOUND as usize {
        return Err(ScopeReadError::Overflow(
            "provider profile scope exceeds the bounded limit",
        ));
    }
    Ok(rows)
}

pub(super) async fn provider_profiles(
    service: &OrmAiConfigurationService,
    principal: &AuthPrincipal,
    scope: AiScope,
) -> Result<Vec<AiProviderProfileView>, AiError> {
    service
        .read_provider_profiles(principal, &scope)
        .await?
        .iter()
        .map(provider_view)
        .collect()
}

pub(super) async fn upsert_provider_profile(
    service: &OrmAiConfigurationService,
    principal: &AuthPrincipal,
    input: UpsertAiProviderProfileInput,
) -> Result<AiProviderProfileView, AiError> {
    service.require_recent_mfa(principal)?;
    let scope: AiScope = input.scope.into();
    service
        .require_access(
            principal,
            &scope,
            AiConfigurationAction::ManageProviderProfiles,
        )
        .await?;
    let display_name = input.display_name.trim().to_owned();
    if display_name.is_empty() || display_name.len() > 200 {
        return Err(AiError::InvalidInput(
            "invalid provider display name".to_owned(),
        ));
    }
    let base_url = normalize_endpoint(
        input.provider_kind,
        input.base_url,
        service.endpoint_policy.as_ref(),
    )?;
    let data_policy = provider_data_policy(input.provider_kind, input.openai_compatible)?;
    let actor_kind = principal_kind(principal);
    let actor_subject = principal.subject().to_owned();
    let scope_hash = scope_key(&scope);
    let provider_kind = input.provider_kind.as_str().to_owned();
    let expected_version = input.expected_version;
    let profile_id = input.id;
    // The provider kind and endpoint decide where an attached credential is
    // sent, so moving a credentialed profile also needs credential
    // authority. The transaction re-checks the same condition against the
    // row it updates.
    let credentialed_move_authorized = match (profile_id, expected_version) {
        (Some(id), Some(expected_version)) => {
            let current = service.profile(id).await?;
            if current.scope_key != scope_hash {
                return Err(AiError::NotFound);
            }
            if current.row_version != expected_version {
                return Err(AiError::Conflict);
            }
            if moves_credentialed_endpoint(&current, &provider_kind, base_url.as_deref()) {
                service
                    .require_access(
                        principal,
                        &scope,
                        AiConfigurationAction::ManageProviderCredentials,
                    )
                    .await?;
                true
            } else {
                false
            }
        }
        _ => false,
    };
    let profile = service
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let mut reason_code = "configuration_updated";
                let profile = match (profile_id, expected_version) {
                    (None, None) => tx
                        .insert::<AiProviderProfileRecord>(CreateAiProviderProfileRecordInput {
                            scope_key: scope_hash,
                            scope_kind: scope.kind,
                            scope_id: scope.id,
                            tenant_id: scope.tenant_id,
                            provider_kind,
                            display_name,
                            base_url,
                            credential_reference: None,
                            enabled: input.enabled,
                            data_policy,
                            limits: json!({}),
                        })
                        .await
                        .map_err(OrmPublicError::from)?,
                    (Some(id), Some(expected_version)) => {
                        let current = tx
                            .find_by_id::<AiProviderProfileRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        // The authority decision above was made for exactly this
                        // version; any other version is a race and reports Conflict.
                        if current.scope_key != scope_hash {
                            return Err(OrmPublicError::not_found());
                        }
                        if current.row_version != expected_version {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if provider_kind == AiProviderKindInput::LocalHarness.as_str()
                            && current.credential_reference.is_some()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
                        }
                        reason_code = update_reason_code(
                            &current,
                            &provider_kind,
                            base_url.as_deref(),
                            credentialed_move_authorized,
                        )?;
                        match tx
                            .compare_and_swap::<AiProviderProfileRecord>(
                                &id,
                                expected_version,
                                AiProviderProfileRecordWhereInput::default(),
                                UpdateAiProviderProfileRecordInput {
                                    provider_kind: Some(provider_kind),
                                    display_name: Some(display_name),
                                    base_url: Some(base_url),
                                    data_policy: Some(data_policy),
                                    enabled: Some(input.enabled),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(profile) => profile,
                            ConditionalUpdateOutcome::NotFound => {
                                return Err(OrmPublicError::not_found());
                            }
                            ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        }
                    }
                    _ => return Err(OrmPublicError::new(OrmErrorCode::InvalidInput)),
                };
                insert_audit(
                    tx,
                    AuditFact {
                        actor_principal_kind: &actor_kind,
                        actor_subject: &actor_subject,
                        action: "ai.provider_profile.upsert",
                        resource_kind: "provider_profile",
                        resource_reference: &profile.id.to_string(),
                        outcome: "allowed",
                        reason_code,
                        policy_version: None,
                    },
                )
                .await?;
                Ok(profile)
            })
        })
        .await
        .map_err(map_transaction)?;
    provider_view(&profile)
}

/// Returns whether an update would send an attached credential somewhere
/// else: a credential is present and the provider kind or normalized endpoint
/// changes.
fn moves_credentialed_endpoint(
    current: &AiProviderProfileRecord,
    provider_kind: &str,
    base_url: Option<&str>,
) -> bool {
    current.credential_reference.is_some()
        && (current.provider_kind != provider_kind || current.base_url.as_deref() != base_url)
}

/// Decides, against the row read inside the update transaction, whether a
/// profile update may proceed and which audit reason it records.
///
/// A move of a credentialed endpoint is allowed only when credential authority
/// was checked for that move before the transaction; otherwise it is refused
/// as forbidden.
pub(super) fn update_reason_code(
    current: &AiProviderProfileRecord,
    provider_kind: &str,
    base_url: Option<&str>,
    credential_authority_checked: bool,
) -> Result<&'static str, OrmPublicError> {
    if !moves_credentialed_endpoint(current, provider_kind, base_url) {
        Ok("configuration_updated")
    } else if credential_authority_checked {
        Ok("credentialed_endpoint_changed")
    } else {
        Err(OrmPublicError::new(OrmErrorCode::Forbidden))
    }
}

pub(super) fn profile_scope(record: &AiProviderProfileRecord) -> AiScope {
    AiScope {
        kind: record.scope_kind.clone(),
        id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
    }
}
