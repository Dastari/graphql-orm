//! Provider-profile credential removal and cleanup scheduling.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::super::audit::{AuditFact, insert_audit};
use super::super::provider_profile_policy::{profile_scope, provider_view};
use super::super::service::OrmAiConfigurationService;
use crate::orm_support::{map_transaction, principal_kind};
use crate::persistence::{
    AiProviderProfileRecord, AiProviderProfileRecordWhereInput, AiSecretCleanupRecord,
    CreateAiSecretCleanupRecordInput, UpdateAiProviderProfileRecordInput,
};
use crate::{
    AiConfigurationAction, AiError, AiProviderProfileView, RemoveAiProviderCredentialInput,
    SecretRef,
};

impl OrmAiConfigurationService {
    pub(in super::super) async fn remove_provider_credential_impl(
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
