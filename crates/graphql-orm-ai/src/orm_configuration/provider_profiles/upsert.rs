//! Provider-profile creation and compare-and-swap updates.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;

use super::super::audit::{AuditFact, insert_audit, scope_key};
use super::super::provider_profile_policy::{
    moves_credentialed_endpoint, normalize_endpoint, provider_data_policy, provider_view,
    update_reason_code,
};
use super::super::service::OrmAiConfigurationService;
use crate::orm_support::{map_transaction, principal_kind};
use crate::persistence::{
    AiProviderProfileRecord, AiProviderProfileRecordWhereInput, CreateAiProviderProfileRecordInput,
    UpdateAiProviderProfileRecordInput,
};
use crate::{
    AiConfigurationAction, AiError, AiProviderKindInput, AiProviderProfileView, AiScope,
    UpsertAiProviderProfileInput,
};

impl OrmAiConfigurationService {
    pub(in super::super) async fn upsert_provider_profile_impl(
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
}
