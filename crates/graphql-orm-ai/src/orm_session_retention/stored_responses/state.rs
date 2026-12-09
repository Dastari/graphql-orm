//! Shared ledger states, claim/result types, and audit helpers for stored
//! provider response cleanup.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::persistence::{
    AiAuditEventRecord, AiStoredProviderResponseRecord, AiStoredProviderResponseRecordWhereInput,
    CreateAiAuditEventRecordInput,
};
use crate::{AiOrmBackend, ProviderKind};

pub(in crate::orm_session_retention) const RETAINED: &str = "retained";
pub(super) const DELETE_REQUIRED: &str = "delete_required";
pub(super) const IN_PROGRESS: &str = "cleanup_in_progress";
pub(super) const BACKOFF: &str = "cleanup_backoff";
pub(super) const UNCONFIRMED: &str = "cleanup_unconfirmed";

pub(super) fn parse_recorded_kind(value: &str) -> Option<ProviderKind> {
    (value == ProviderKind::OpenAi.as_str()).then_some(ProviderKind::OpenAi)
}

pub(super) fn retained_for_session(session_id: Uuid) -> AiStoredProviderResponseRecordWhereInput {
    AiStoredProviderResponseRecordWhereInput {
        session_id: Some(UuidFilter {
            eq: Some(session_id),
            ..Default::default()
        }),
        cleanup_state: Some(StringFilter {
            eq: Some(RETAINED.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// What the deletion boundary reported for one claimed response.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeletionResult {
    /// Acknowledged and confirmed absent.
    Confirmed,
    /// Sent but absence was not confirmed.
    Unconfirmed,
    /// The boundary does not own this kind or profile and sent nothing.
    Unrouted,
}

pub(super) enum StoredResponseClaim {
    /// Claimed with intent recorded; send the deletion request.
    Send(Box<AiStoredProviderResponseRecord>, bool),
    /// The attempt bound was already reached; recorded as unconfirmed.
    Unconfirmed,
    /// Another worker claimed or changed the row first.
    Deferred,
}

pub(super) async fn insert_cleanup_audit(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    id: Uuid,
    outcome: &str,
    correlation_id: String,
) -> Result<(), OrmPublicError> {
    let reason_code = match outcome {
        "succeeded" => "stored_response_deleted",
        "unconfirmed" => "stored_response_cleanup_attempts_exhausted",
        "unrouted" => "stored_response_boundary_not_configured",
        _ => "stored_response_cleanup_unconfirmed",
    };
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: "session-retention".to_owned(),
        action: "delete_stored_provider_response".to_owned(),
        resource_kind: "ai_stored_provider_response".to_owned(),
        resource_reference: id.to_string(),
        outcome: outcome.to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id,
        causation_id: Some(id.to_string()),
        policy_version: Some("stored-response-cleanup-v1".to_owned()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
