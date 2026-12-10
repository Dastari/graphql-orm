//! Policy lookup, validation, view mapping, and mode conversion helpers.

use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::TransactionMode;

use super::super::audit::scope_key;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiContentProtectionPolicyRecord, AiContentProtectionPolicyRecordWhereInput,
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput,
};
use crate::{
    AiContentProtectionMode, AiContentProtectionPolicyView, AiError, AiRetentionPolicyView,
    AiScope, SetAiRetentionPolicyInput,
};

pub(super) async fn load_content_policy(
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

pub(super) async fn load_retention_policy(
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

pub(super) fn content_policy_view(
    record: &AiContentProtectionPolicyRecord,
) -> AiContentProtectionPolicyView {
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

pub(super) fn retention_policy_view(record: &AiRetentionPolicyRecord) -> AiRetentionPolicyView {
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

pub(super) fn validate_retention_input(input: &SetAiRetentionPolicyInput) -> Result<(), AiError> {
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

pub(super) fn protection_mode_value(mode: AiContentProtectionMode) -> &'static str {
    match mode {
        AiContentProtectionMode::DatabaseManaged => "database_managed",
        AiContentProtectionMode::ApplicationEncrypted => "application_encrypted",
    }
}

pub(super) fn parse_protection_mode(value: &str) -> Result<AiContentProtectionMode, AiError> {
    match value {
        "database_managed" => Ok(AiContentProtectionMode::DatabaseManaged),
        "application_encrypted" => Ok(AiContentProtectionMode::ApplicationEncrypted),
        _ => Err(AiError::InvalidConfiguration(
            "unknown content-protection mode".to_owned(),
        )),
    }
}
