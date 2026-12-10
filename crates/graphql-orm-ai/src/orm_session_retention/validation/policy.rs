//! Retention policy validation and session scope derivation for ORM session
//! retention.

use super::super::support::MAXIMUM_RETENTION_SECONDS;
use crate::AiScope;
use crate::persistence::{AiRetentionPolicyRecord, AiSessionRecord};

pub(crate) fn valid_policy(
    policy: &AiRetentionPolicyRecord,
    scope: &AiScope,
    scope_key: &str,
) -> bool {
    let durations = [
        policy.message_retention_seconds,
        Some(policy.delta_retention_seconds),
        Some(policy.raw_payload_retention_seconds),
        Some(policy.audit_retention_seconds),
        Some(policy.deleted_content_purge_seconds),
        policy.inbox_event_retention_seconds,
    ];
    policy.scope_key.as_deref() == Some(scope_key)
        && policy.scope_kind == scope.kind
        && policy.scope_id == scope.id
        && policy.tenant_id == scope.tenant_id
        && durations
            .into_iter()
            .flatten()
            .all(|seconds| (60..=MAXIMUM_RETENTION_SECONDS).contains(&seconds))
        && policy
            .inbox_minimum_events
            .is_some_and(|value| (1..=100_000).contains(&value))
}

pub(crate) fn session_scope(session: &AiSessionRecord) -> AiScope {
    AiScope {
        kind: session.scope_kind.clone(),
        id: session.scope_id.clone(),
        tenant_id: session.tenant_id.clone(),
    }
}
