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
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput,
    CreateAiContentProtectionPolicyRecordInput, CreateAiRetentionPolicyRecordInput,
    UpdateAiContentProtectionPolicyRecordInput, UpdateAiRetentionPolicyRecordInput,
};
use crate::{
    AiConfigurationAction, AiContentProtectionMode, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtectionPolicyView, AiError,
    AiRetentionPolicyView, AiScope, SetAiContentProtectionPolicyInput, SetAiRetentionPolicyInput,
};

impl OrmAiConfigurationService {
    pub(super) async fn content_protection_policy_impl(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiContentProtectionPolicyView>, AiError> {
        self.require_access(
            principal,
            &scope,
            AiConfigurationAction::ReadContentProtection,
        )
        .await?;
        Ok(load_content_policy(&self.database, &scope)
            .await?
            .as_ref()
            .map(content_policy_view))
    }

    pub(super) async fn retention_policy_impl(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiRetentionPolicyView>, AiError> {
        self.require_access(principal, &scope, AiConfigurationAction::ReadRetention)
            .await?;
        Ok(load_retention_policy(&self.database, &scope)
            .await?
            .as_ref()
            .map(retention_policy_view))
    }

    pub(super) async fn set_content_protection_policy_impl(
        &self,
        principal: &AuthPrincipal,
        input: SetAiContentProtectionPolicyInput,
    ) -> Result<AiContentProtectionPolicyView, AiError> {
        self.require_recent_mfa(principal)?;
        let scope: AiScope = input.scope.into();
        self.require_access(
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
        let now = self.clock.now().unix_timestamp();
        let record = self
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

    pub(super) async fn set_retention_policy_impl(
        &self,
        principal: &AuthPrincipal,
        input: SetAiRetentionPolicyInput,
    ) -> Result<AiRetentionPolicyView, AiError> {
        self.require_recent_mfa(principal)?;
        validate_retention_input(&input)?;
        let scope: AiScope = input.scope.into();
        self.require_access(principal, &scope, AiConfigurationAction::ManageRetention)
            .await?;
        let scope_hash = scope_key(&scope);
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let expected_version = input.expected_version;
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let existing = tx
                        .query::<AiRetentionPolicyRecord>()
                        .filter(AiRetentionPolicyRecordWhereInput {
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
                            .insert::<AiRetentionPolicyRecord>(CreateAiRetentionPolicyRecordInput {
                                scope_key: Some(scope_hash),
                                scope_kind: scope.kind,
                                scope_id: scope.id,
                                tenant_id: scope.tenant_id,
                                message_retention_seconds: input.message_retention_seconds,
                                delta_retention_seconds: input.delta_retention_seconds,
                                raw_payload_retention_seconds: input.raw_payload_retention_seconds,
                                audit_retention_seconds: input.audit_retention_seconds,
                                deleted_content_purge_seconds: input.deleted_content_purge_seconds,
                                provider_file_delete_required: input.provider_file_delete_required,
                                inbox_event_retention_seconds: Some(
                                    input.inbox_event_retention_seconds,
                                ),
                                inbox_minimum_events: Some(input.inbox_minimum_events),
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                        (Some(current), Some(expected_version)) => match tx
                            .compare_and_swap::<AiRetentionPolicyRecord>(
                                &current.id,
                                expected_version,
                                AiRetentionPolicyRecordWhereInput {
                                    scope_key: Some(StringFilter {
                                        eq: Some(scope_hash),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiRetentionPolicyRecordInput {
                                    message_retention_seconds: Some(
                                        input.message_retention_seconds,
                                    ),
                                    delta_retention_seconds: Some(input.delta_retention_seconds),
                                    raw_payload_retention_seconds: Some(
                                        input.raw_payload_retention_seconds,
                                    ),
                                    audit_retention_seconds: Some(input.audit_retention_seconds),
                                    deleted_content_purge_seconds: Some(
                                        input.deleted_content_purge_seconds,
                                    ),
                                    provider_file_delete_required: Some(
                                        input.provider_file_delete_required,
                                    ),
                                    inbox_event_retention_seconds: Some(Some(
                                        input.inbox_event_retention_seconds,
                                    )),
                                    inbox_minimum_events: Some(Some(input.inbox_minimum_events)),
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
                            action: "ai.retention_policy.set",
                            resource_kind: "retention_policy",
                            resource_reference: &record.id.to_string(),
                            outcome: "allowed",
                            reason_code: "retention_policy_updated",
                            policy_version: Some(record.row_version.to_string()),
                        },
                    )
                    .await?;
                    Ok(record)
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(retention_policy_view(&record))
    }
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

async fn load_retention_policy(
    database: &Database<AiOrmBackend>,
    scope: &AiScope,
) -> Result<Option<AiRetentionPolicyRecord>, AiError> {
    let scope_hash = scope_key(scope);
    let rows = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiRetentionPolicyRecord>()
                    .filter(AiRetentionPolicyRecordWhereInput {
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
            "multiple retention policies exist for one scope".to_owned(),
        ));
    }
    let record = rows.into_iter().next();
    if record.as_ref().is_some_and(|record| {
        record.inbox_event_retention_seconds.is_none() || record.inbox_minimum_events.is_none()
    }) {
        return Err(AiError::RuntimeNotReady);
    }
    Ok(record)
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

fn retention_policy_view(record: &AiRetentionPolicyRecord) -> AiRetentionPolicyView {
    AiRetentionPolicyView {
        scope_kind: record.scope_kind.clone(),
        scope_id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
        message_retention_seconds: record.message_retention_seconds,
        delta_retention_seconds: record.delta_retention_seconds,
        raw_payload_retention_seconds: record.raw_payload_retention_seconds,
        audit_retention_seconds: record.audit_retention_seconds,
        deleted_content_purge_seconds: record.deleted_content_purge_seconds,
        provider_file_delete_required: record.provider_file_delete_required,
        inbox_event_retention_seconds: record.inbox_event_retention_seconds.unwrap_or_default(),
        inbox_minimum_events: record.inbox_minimum_events.unwrap_or_default(),
        row_version: record.row_version,
        updated_at: record.updated_at,
    }
}

fn validate_retention_input(input: &SetAiRetentionPolicyInput) -> Result<(), AiError> {
    const MINIMUM_RETENTION_SECONDS: i64 = 60;
    const MAXIMUM_RETENTION_SECONDS: i64 = 315_576_000;
    let durations = [
        Some(input.delta_retention_seconds),
        Some(input.raw_payload_retention_seconds),
        Some(input.audit_retention_seconds),
        Some(input.deleted_content_purge_seconds),
        Some(input.inbox_event_retention_seconds),
        input.message_retention_seconds,
    ];
    if durations
        .into_iter()
        .flatten()
        .any(|seconds| !(MINIMUM_RETENTION_SECONDS..=MAXIMUM_RETENTION_SECONDS).contains(&seconds))
        || !(1..=100_000).contains(&input.inbox_minimum_events)
    {
        return Err(AiError::InvalidInput(
            "invalid AI retention policy bounds".to_owned(),
        ));
    }
    Ok(())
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
