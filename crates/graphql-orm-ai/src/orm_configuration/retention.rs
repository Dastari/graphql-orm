//! Retention policy reads, updates, validation, and view mapping.

use agql_auth::AuthPrincipal;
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
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput, CreateAiRetentionPolicyRecordInput,
    UpdateAiRetentionPolicyRecordInput,
};
use crate::{
    AiConfigurationAction, AiError, AiRetentionPolicyView, AiScope, SetAiRetentionPolicyInput,
};

pub(super) async fn retention_policy(
    service: &OrmAiConfigurationService,
    principal: &AuthPrincipal,
    scope: AiScope,
) -> Result<Option<AiRetentionPolicyView>, AiError> {
    service
        .require_access(principal, &scope, AiConfigurationAction::ReadRetention)
        .await?;
    Ok(load_retention_policy(&service.database, &scope)
        .await?
        .as_ref()
        .map(retention_policy_view))
}

pub(super) async fn set_retention_policy(
    service: &OrmAiConfigurationService,
    principal: &AuthPrincipal,
    input: SetAiRetentionPolicyInput,
) -> Result<AiRetentionPolicyView, AiError> {
    service.require_recent_mfa(principal)?;
    validate_retention_input(&input)?;
    let scope: AiScope = input.scope.into();
    service
        .require_access(principal, &scope, AiConfigurationAction::ManageRetention)
        .await?;
    let scope_hash = scope_key(&scope);
    let actor_kind = principal_kind(principal);
    let actor_subject = principal.subject().to_owned();
    let expected_version = input.expected_version;
    let record = service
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
                                message_retention_seconds: Some(input.message_retention_seconds),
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
