//! Content-protection policy reads, updates, and resolver implementation.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::audit::{AuditFact, insert_audit, scope_key};
use super::service::OrmAiConfigurationService;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, principal_kind};
use crate::persistence::{
    AiContentProtectionPolicyRecord, AiContentProtectionPolicyRecordWhereInput,
    CreateAiContentProtectionPolicyRecordInput, UpdateAiContentProtectionPolicyRecordInput,
};
use crate::{
    AiConfigurationAction, AiContentProtectionMode, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtectionPolicyView, AiError, AiScope,
    SetAiContentProtectionPolicyInput,
};

pub(super) async fn content_protection_policy(
    service: &OrmAiConfigurationService,
    principal: &AuthPrincipal,
    scope: AiScope,
) -> Result<Option<AiContentProtectionPolicyView>, AiError> {
    service
        .require_access(
            principal,
            &scope,
            AiConfigurationAction::ReadContentProtection,
        )
        .await?;
    Ok(load_content_policy(&service.database, &scope)
        .await?
        .as_ref()
        .map(content_policy_view))
}

pub(super) async fn set_content_protection_policy(
    service: &OrmAiConfigurationService,
    principal: &AuthPrincipal,
    input: SetAiContentProtectionPolicyInput,
) -> Result<AiContentProtectionPolicyView, AiError> {
    service.require_recent_mfa(principal)?;
    let scope: AiScope = input.scope.into();
    service
        .require_access(
            principal,
            &scope,
            AiConfigurationAction::ManageContentProtection,
        )
        .await?;
    let mode: AiContentProtectionMode = input.mode.into();
    match (mode, input.key_policy_reference.as_deref()) {
        (AiContentProtectionMode::DatabaseManaged, Some(_))
        | (AiContentProtectionMode::ApplicationEncrypted, None) => {
            return Err(AiError::InvalidInput(
                "content-protection key policy does not match mode".to_owned(),
            ));
        }
        _ => {}
    }
    let scope_hash = scope_key(&scope);
    let actor_kind = principal_kind(principal);
    let actor_subject = principal.subject().to_owned();
    let expected_version = input.expected_version;
    let protection_mode = protection_mode_value(mode).to_owned();
    let ready = mode == AiContentProtectionMode::DatabaseManaged;
    let migration_state = if ready { "ready" } else { "pending" }.to_owned();
    let key_policy_reference = input.key_policy_reference;
    let now = service.clock.now().unix_timestamp();
    let record = service
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let existing = tx
                    .query::<AiContentProtectionPolicyRecord>()
                    .filter(AiContentProtectionPolicyRecordWhereInput {
                        scope_key: Some(StringFilter {
                            eq: Some(scope_hash.clone()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                if existing.len() > 1 {
                    return Err(OrmPublicError::new(
                        OrmErrorCode::AuthorizationMisconfigured,
                    ));
                }
                let record = match (existing.into_iter().next(), expected_version) {
                    (None, None) => tx
                        .insert::<AiContentProtectionPolicyRecord>(
                            CreateAiContentProtectionPolicyRecordInput {
                                scope_key: scope_hash,
                                scope_kind: scope.kind,
                                scope_id: scope.id,
                                tenant_id: scope.tenant_id,
                                protection_mode,
                                key_policy_reference,
                                key_version: None,
                                migration_state,
                                ready,
                                effective_at: now,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?,
                    (Some(current), Some(expected_version)) => match tx
                        .compare_and_swap::<AiContentProtectionPolicyRecord>(
                            &current.id,
                            expected_version,
                            AiContentProtectionPolicyRecordWhereInput::default(),
                            UpdateAiContentProtectionPolicyRecordInput {
                                protection_mode: Some(protection_mode),
                                key_policy_reference: Some(key_policy_reference),
                                key_version: Some(None),
                                migration_state: Some(migration_state),
                                ready: Some(ready),
                                effective_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(record) => record,
                        ConditionalUpdateOutcome::NotFound => {
                            return Err(OrmPublicError::not_found());
                        }
                        ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    },
                    _ => return Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                };
                insert_audit(
                    tx,
                    AuditFact {
                        actor_principal_kind: &actor_kind,
                        actor_subject: &actor_subject,
                        action: "ai.content_protection.set",
                        resource_kind: "content_protection_policy",
                        resource_reference: &record.id.to_string(),
                        outcome: "allowed",
                        reason_code: "content_protection_updated",
                        policy_version: None,
                    },
                )
                .await?;
                Ok(record)
            })
        })
        .await
        .map_err(map_transaction)?;
    Ok(content_policy_view(&record))
}

#[async_trait]
impl AiContentProtectionPolicyResolver for OrmAiConfigurationService {
    async fn resolve(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        self.require_access(
            principal,
            scope,
            AiConfigurationAction::ReadContentProtection,
        )
        .await?;
        let record = load_content_policy(&self.database, scope)
            .await?
            .ok_or(AiError::RuntimeNotReady)?;
        let mode = parse_protection_mode(&record.protection_mode)?;
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode,
            key_policy_reference: record.key_policy_reference,
            version: u64::try_from(record.row_version).map_err(|_| AiError::PersistenceFailed)?,
            ready: record.ready && record.migration_state == "ready",
        })
    }
}

async fn load_content_policy(
    database: &Database<AiOrmBackend>,
    scope: &AiScope,
) -> Result<Option<AiContentProtectionPolicyRecord>, AiError> {
    let scope_hash = scope_key(scope);
    let rows = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiContentProtectionPolicyRecord>()
                    .filter(AiContentProtectionPolicyRecordWhereInput {
                        scope_key: Some(StringFilter {
                            eq: Some(scope_hash),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .map_err(map_transaction)?;
    if rows.len() > 1 {
        return Err(AiError::InvalidConfiguration(
            "multiple content-protection policies exist for one scope".to_owned(),
        ));
    }
    Ok(rows.into_iter().next())
}

fn content_policy_view(record: &AiContentProtectionPolicyRecord) -> AiContentProtectionPolicyView {
    AiContentProtectionPolicyView {
        scope_kind: record.scope_kind.clone(),
        scope_id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
        protection_mode: record.protection_mode.clone(),
        ready: record.ready && record.migration_state == "ready",
        row_version: record.row_version,
        effective_at: record.effective_at,
    }
}

fn protection_mode_value(mode: AiContentProtectionMode) -> &'static str {
    match mode {
        AiContentProtectionMode::DatabaseManaged => "database_managed",
        AiContentProtectionMode::ApplicationEncrypted => "application_encrypted",
    }
}

fn parse_protection_mode(value: &str) -> Result<AiContentProtectionMode, AiError> {
    match value {
        "database_managed" => Ok(AiContentProtectionMode::DatabaseManaged),
        "application_encrypted" => Ok(AiContentProtectionMode::ApplicationEncrypted),
        _ => Err(AiError::InvalidConfiguration(
            "unknown content-protection mode".to_owned(),
        )),
    }
}
