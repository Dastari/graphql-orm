use agql_auth::AuthPrincipal;
use sha2::{Digest, Sha256};

use crate::orm_support::principal_identity;
use crate::persistence::{AiMessageRecord, AiSessionRecord};
use crate::{AiError, AiMessageView, AiScope, AiSessionTitleActor, AiSessionView};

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

pub(crate) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    match error {
        crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
        _ => AiError::PersistenceFailed,
    }
}
