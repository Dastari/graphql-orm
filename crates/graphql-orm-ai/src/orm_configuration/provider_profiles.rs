use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;

use super::audit::{AuditFact, insert_audit, scope_key};
use super::provider_profile_policy::{
    CONFIGURABLE_PROFILE_ENDPOINT_KINDS, moves_credentialed_endpoint, normalize_endpoint,
    profile_endpoint_path_contract, profile_scope, provider_data_policy, provider_view,
    update_reason_code,
};
use super::service::OrmAiConfigurationService;
use super::types::AiProviderProfileEndpointIssue;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction, principal_kind};
use crate::persistence::{
    AiProviderProfileRecord, AiProviderProfileRecordWhereInput, AiSecretCleanupRecord,
    CreateAiProviderProfileRecordInput, CreateAiSecretCleanupRecordInput,
    UpdateAiProviderProfileRecordInput,
};
use crate::{
    AiConfigurationAction, AiError, AiProviderEndpointPathError, AiProviderKindInput,
    AiProviderProfileView, AiScope, RemoveAiProviderCredentialInput, SecretRef,
    UpsertAiProviderProfileInput,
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

    pub(super) async fn provider_profiles_impl(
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

    async fn profile(&self, id: Uuid) -> Result<AiProviderProfileRecord, AiError> {
        AiProviderProfileRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)
    }

    pub(super) async fn upsert_provider_profile_impl(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiProviderProfileInput,
    ) -> Result<AiProviderProfileView, AiError> {
        self.require_recent_mfa(principal)?;
        let scope: AiScope = input.scope.into();
        self.require_access(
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
            self.endpoint_policy.as_ref(),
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
                let current = self.profile(id).await?;
                if current.scope_key != scope_hash {
                    return Err(AiError::NotFound);
                }
                if current.row_version != expected_version {
                    return Err(AiError::Conflict);
                }
                if moves_credentialed_endpoint(&current, &provider_kind, base_url.as_deref()) {
                    self.require_access(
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
        let profile = self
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

    pub(super) async fn set_provider_credential_impl(
        &self,
        principal: &AuthPrincipal,
        profile_id: Uuid,
        credential: SecretString,
        expected_version: i64,
    ) -> Result<AiProviderProfileView, AiError> {
        self.require_recent_mfa(principal)?;
        let existing = self.profile(profile_id).await?;
        let scope = profile_scope(&existing);
        self.require_access(
            principal,
            &scope,
            AiConfigurationAction::ManageProviderCredentials,
        )
        .await
        .map_err(|error| match error {
            AiError::Forbidden => AiError::NotFound,
            other => other,
        })?;
        if existing.provider_kind == AiProviderKindInput::LocalHarness.as_str() {
            return Err(AiError::InvalidInput(
                "local-harness profiles do not accept provider credentials".to_owned(),
            ));
        }
        if existing.row_version != expected_version {
            return Err(AiError::Conflict);
        }
        let new_reference = self
            .secret_store
            .put(None, credential)
            .await
            .map_err(|_| AiError::PersistenceFailed)?;
        let previous_reference = existing
            .credential_reference
            .as_deref()
            .map(|reference| SecretRef::parse(reference.to_owned()))
            .transpose()
            .map_err(|_| AiError::InvalidConfiguration("invalid secret reference".to_owned()))?;
        let cleanup_id = previous_reference.as_ref().map(|_| Uuid::new_v4());
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let new_reference_value = new_reference.as_str().to_owned();
        let previous_for_tx = previous_reference.clone();
        let cleanup_scope_key = crate::ai_scope_key(&scope);
        let now = self.clock.now().unix_timestamp();
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiProviderProfileRecord>(&profile_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.row_version != expected_version {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let profile = match tx
                        .compare_and_swap::<AiProviderProfileRecord>(
                            &profile_id,
                            expected_version,
                            AiProviderProfileRecordWhereInput::default(),
                            UpdateAiProviderProfileRecordInput {
                                credential_reference: Some(Some(new_reference_value)),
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
                    };
                    if let (Some(cleanup_id), Some(previous)) =
                        (cleanup_id, previous_for_tx.as_ref())
                    {
                        tx.insert::<AiSecretCleanupRecord>(CreateAiSecretCleanupRecordInput {
                            id: cleanup_id,
                            secret_reference: previous.as_str().to_owned(),
                            scope_key: Some(cleanup_scope_key.clone()),
                            reason_code: "credential_rotated".to_owned(),
                            state: "pending".to_owned(),
                            retry_count: 0,
                            next_attempt_at: Some(now),
                            completed_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    insert_audit(
                        tx,
                        AuditFact {
                            actor_principal_kind: &actor_kind,
                            actor_subject: &actor_subject,
                            action: "ai.provider_credential.set",
                            resource_kind: "provider_profile",
                            resource_reference: &profile_id.to_string(),
                            outcome: "allowed",
                            reason_code: "credential_rotated",
                            policy_version: None,
                        },
                    )
                    .await?;
                    Ok(profile)
                })
            })
            .await;
        let profile = match result {
            Ok(profile) => profile,
            Err(error) => {
                let _ = self.secret_store.delete(&new_reference).await;
                return Err(map_transaction(error));
            }
        };
        self.complete_cleanup(cleanup_id).await;
        provider_view(&profile)
    }

    pub(super) async fn remove_provider_credential_impl(
        &self,
        principal: &AuthPrincipal,
        input: RemoveAiProviderCredentialInput,
    ) -> Result<AiProviderProfileView, AiError> {
        self.require_recent_mfa(principal)?;
        let existing = self.profile(input.profile_id).await?;
        let scope = profile_scope(&existing);
        self.require_access(
            principal,
            &scope,
            AiConfigurationAction::ManageProviderCredentials,
        )
        .await
        .map_err(|error| match error {
            AiError::Forbidden => AiError::NotFound,
            other => other,
        })?;
        if existing.row_version != input.expected_version {
            return Err(AiError::Conflict);
        }
        let previous_reference = existing
            .credential_reference
            .as_deref()
            .map(|reference| SecretRef::parse(reference.to_owned()))
            .transpose()
            .map_err(|_| AiError::InvalidConfiguration("invalid secret reference".to_owned()))?;
        let cleanup_id = previous_reference.as_ref().map(|_| Uuid::new_v4());
        let previous_for_tx = previous_reference.clone();
        let cleanup_scope_key = crate::ai_scope_key(&scope);
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let profile_id = input.profile_id;
        let expected_version = input.expected_version;
        let now = self.clock.now().unix_timestamp();
        let profile = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let profile = match tx
                        .compare_and_swap::<AiProviderProfileRecord>(
                            &profile_id,
                            expected_version,
                            AiProviderProfileRecordWhereInput::default(),
                            UpdateAiProviderProfileRecordInput {
                                credential_reference: Some(None),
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
                    };
                    if let (Some(cleanup_id), Some(previous)) =
                        (cleanup_id, previous_for_tx.as_ref())
                    {
                        tx.insert::<AiSecretCleanupRecord>(CreateAiSecretCleanupRecordInput {
                            id: cleanup_id,
                            secret_reference: previous.as_str().to_owned(),
                            scope_key: Some(cleanup_scope_key.clone()),
                            reason_code: "credential_removed".to_owned(),
                            state: "pending".to_owned(),
                            retry_count: 0,
                            next_attempt_at: Some(now),
                            completed_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    insert_audit(
                        tx,
                        AuditFact {
                            actor_principal_kind: &actor_kind,
                            actor_subject: &actor_subject,
                            action: "ai.provider_credential.remove",
                            resource_kind: "provider_profile",
                            resource_reference: &profile_id.to_string(),
                            outcome: "allowed",
                            reason_code: "credential_removed",
                            policy_version: None,
                        },
                    )
                    .await?;
                    Ok(profile)
                })
            })
            .await
            .map_err(map_transaction)?;
        self.complete_cleanup(cleanup_id).await;
        provider_view(&profile)
    }
}
