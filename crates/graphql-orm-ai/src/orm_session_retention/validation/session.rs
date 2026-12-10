//! Cursor, session, message, and proposal validation for ORM session
//! retention.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use super::policy::session_scope;
use crate::AiError;
use crate::persistence::{
    AiMessageRecord, AiProposalItemRecord, AiProposalRecord, AiSessionRecord,
};

pub(in crate::orm_session_retention) fn validate_cursor(
    cursor: Option<&str>,
) -> Result<(), AiError> {
    if cursor.is_some_and(|value| {
        value.is_empty() || value.len() > 4_096 || value.chars().any(char::is_control)
    }) {
        return Err(AiError::InvalidInput(
            "invalid session-retention cursor".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_session(session: &AiSessionRecord) -> Result<(), OrmPublicError> {
    let scope = session_scope(session);
    let lifecycle_is_valid = match session.state.as_str() {
        "active" | "archived" => session.deleted_at.is_none() && !session.title.trim().is_empty(),
        "deleting" => session.deleted_at.is_some() && !session.title.trim().is_empty(),
        "deleted" => session.deleted_at.is_some() && session.title.is_empty(),
        _ => false,
    };
    if session.id.is_nil()
        || session.owner_principal_kind.trim().is_empty()
        || session.owner_subject.trim().is_empty()
        || !lifecycle_is_valid
        || session.title_revision < 0
        || !matches!(
            session.title_source.as_str(),
            "default" | "user" | "reviewed_title_worker"
        )
        || (!session.title.is_empty()
            && (session.title.len() > 4_096 || session.title.chars().any(char::is_control)))
        || session.stream_head < 0
        || session.message_head < 0
        || scope.kind.trim().is_empty()
        || scope.id.trim().is_empty()
        || scope.kind.len() > 128
        || scope.id.len() > 512
        || scope
            .tenant_id
            .as_ref()
            .is_some_and(|tenant| tenant.trim().is_empty() || tenant.len() > 512)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_session_retention) fn validate_message(
    message: &AiMessageRecord,
    session: &AiSessionRecord,
    previous_sequence: Option<i64>,
) -> Result<(), OrmPublicError> {
    if message.session_id != session.id
        || message.sequence <= 0
        || message.sequence > session.message_head
        || previous_sequence.is_some_and(|value| message.sequence <= value)
        || message.content_purged_at.is_some()
        || message.protected_preview.is_none()
        || message.block_count <= 0
        || message.block_count > 4_096
        || message.completion_state != "complete"
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_session_retention) fn validate_proposal(
    proposal: &AiProposalRecord,
    session: &AiSessionRecord,
) -> Result<(), OrmPublicError> {
    if proposal.id.is_nil()
        || proposal.session_id != session.id
        || proposal.run_id.is_nil()
        || proposal.scope_kind != session.scope_kind
        || proposal.scope_id != session.scope_id
        || proposal.scope_kind.trim().is_empty()
        || proposal.scope_kind.len() > 128
        || proposal.scope_id.trim().is_empty()
        || proposal.scope_id.len() > 512
        || proposal.proposal_type.trim().is_empty()
        || proposal.proposal_type.len() > 512
        || proposal.schema_version.trim().is_empty()
        || proposal.schema_version.len() > 512
        || !(0..=10_000).contains(&proposal.item_count)
        || !matches!(
            proposal.state.as_str(),
            "pending_review" | "accepted" | "accepted_edited" | "rejected" | "applied" | "expired"
        )
        || proposal.created_by_subject.trim().is_empty()
        || proposal.created_by_subject.len() > 512
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_session_retention) fn validate_proposal_item(
    item: &AiProposalItemRecord,
    proposal_id: Uuid,
    expected_index: usize,
) -> Result<(), OrmPublicError> {
    if item.id.is_nil()
        || item.proposal_id != proposal_id
        || i64::try_from(expected_index).ok() != Some(item.item_index)
        || item.stable_path.trim().is_empty()
        || item.stable_path.len() > 4_096
        || item
            .review_decision
            .as_ref()
            .is_some_and(|decision| decision.trim().is_empty() || decision.len() > 128)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_session_retention) fn proposal_state_is_terminal(
    proposal: &AiProposalRecord,
    now: i64,
) -> bool {
    matches!(proposal.state.as_str(), "rejected" | "applied" | "expired")
        || (proposal.state == "pending_review"
            && proposal
                .expires_at
                .is_some_and(|expires_at| expires_at <= now))
}
