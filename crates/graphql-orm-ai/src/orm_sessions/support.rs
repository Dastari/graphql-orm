//! Shared session projections, hashing, validation, and error-mapping helpers.

use agql_auth::AuthPrincipal;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::orm_support::principal_identity;
use crate::persistence::{AiMessageRecord, AiRunRecord, AiSessionRecord, AiToolCallRecord};
use crate::{
    AiConversationRunSummary, AiConversationToolCallSummary, AiError, AiMessageView, AiScope,
    AiSessionTitleActor, AiSessionView,
};

pub(super) fn is_owner(principal: &AuthPrincipal, session: &AiSessionRecord) -> bool {
    let (kind, subject) = principal_identity(principal);
    session.owner_principal_kind == kind && session.owner_subject == subject
}

pub(super) fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope(scope, "invalid AI scope")
}

pub(crate) fn session_view(record: &AiSessionRecord) -> Result<AiSessionView, AiError> {
    Ok(AiSessionView {
        execution_selection: record
            .execution_selection
            .as_deref()
            .map(crate::AiSessionExecutionSelection::decode)
            .transpose()?,
        id: record.id,
        scope_kind: record.scope_kind.clone(),
        scope_id: record.scope_id.clone(),
        title: record.title.clone(),
        title_revision: record.title_revision,
        state: record.state.clone(),
        stream_head: record.stream_head,
        last_activity_at: record.last_activity_at,
        archived_at: record.archived_at,
    })
}

pub(crate) fn normalize_title(title: String, maximum_bytes: usize) -> Result<String, AiError> {
    let title = title.trim().to_owned();
    if title.is_empty() || title.len() > maximum_bytes || title.chars().any(char::is_control) {
        return Err(AiError::InvalidInput("invalid session title".to_owned()));
    }
    Ok(title)
}

pub(crate) fn session_title_hash(title: &str, actor: AiSessionTitleActor) -> String {
    let value = format!(
        "graphql-orm-ai-session-title-v1\0{}\0{title}",
        actor.as_str()
    );
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub(super) fn message_view(
    record: &AiMessageRecord,
    preview: String,
    content_purged: bool,
) -> AiMessageView {
    AiMessageView {
        id: record.id,
        session_id: record.session_id,
        sequence: record.sequence,
        role: record.message_role.clone(),
        author_subject: record.author_subject.clone(),
        run_id: record.run_id,
        preview,
        content_purged,
        block_count: record.block_count,
        completion_state: record.completion_state.clone(),
        created_at: record.created_at,
    }
}

pub(super) fn run_summary(record: &AiRunRecord) -> AiConversationRunSummary {
    AiConversationRunSummary {
        id: record.id,
        input_message_id: record.input_message_id,
        state: record.state.clone(),
        attempt_id: record.attempt_id,
        lease_generation: record.lease_generation,
        outcome_code: record.error_code.clone(),
        failure_disposition: None,
        created_at: record.created_at,
    }
}

pub(super) fn tool_call_summary(record: &AiToolCallRecord) -> AiConversationToolCallSummary {
    AiConversationToolCallSummary {
        id: record.id,
        run_id: record.run_id,
        tool_id: record.tool_id.clone(),
        state: record.state.clone(),
        outcome_code: record.authorization_code.clone(),
        provider_turn_index: record.provider_turn_index,
        tool_call_index: record.tool_call_index,
        created_at: record.created_at,
        completed_at: record.completed_at,
    }
}

pub(super) fn bounded_prefix(value: &str, maximum_bytes: usize) -> &str {
    if value.len() <= maximum_bytes {
        return value;
    }
    let mut end = maximum_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub(super) fn message_content_hash(
    text: &str,
    attachment_ids: &[Uuid],
    references: &[crate::AiEntityReferenceInput],
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/message/v1\0");
    hash.update((text.len() as u64).to_be_bytes());
    hash.update(text.as_bytes());
    for id in attachment_ids {
        hash.update(id.as_bytes());
    }
    // A message without references keeps its original hash, so stored
    // idempotency records stay valid. References bind in submission order.
    if !references.is_empty() {
        hash.update(b"\0graphql-orm-ai/message-references/v1\0");
        hash.update((references.len() as u64).to_be_bytes());
        for reference in references {
            for part in [&reference.kind, &reference.id] {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part.as_bytes());
            }
        }
    }
    hex::encode(hash.finalize())
}

pub(crate) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    match error {
        crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
        _ => AiError::PersistenceFailed,
    }
}
