use agql_auth::PrincipalReferenceKind;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::storage::StoredParent;
use super::types::{AiContextSourceMessage, AiPreparedContextCompaction};
use crate::persistence::{AiContextCheckpointRecord, AiMessageRecord, AiSessionRecord};
use crate::{
    AiEgressCapability, AiError, AiProviderCallResult, AiRunLease, AiScope, ProviderEvent,
    ProviderKind,
};

/// Content of one source block as the summarizer sees it.
///
/// An entity-reference block contributes its handle and nothing else. A
/// summary is stored and reused across turns, so it must never contain what a
/// reference resolved to for some principal at some earlier time; whoever
/// uses the conversation later resolves the handle again under their current
/// authority. The handle is rebuilt from the stored kind and identifier, so
/// no other member of a stored block can reach the prompt.
pub(super) fn compaction_block_content(
    block_kind: &str,
    content: serde_json::Value,
) -> Result<serde_json::Value, AiError> {
    if !crate::is_entity_reference_block_kind(block_kind) {
        return Ok(content);
    }
    crate::entity_references::stored_handle(&content)
        .map(|handle| crate::entity_references::stored_handle_content(&handle))
        .ok_or(AiError::Conflict)
}

pub(super) fn validate_result(
    prepared: &AiPreparedContextCompaction,
    result: &AiProviderCallResult,
) -> Result<(), AiError> {
    let manifest = result.model_inference_manifest();
    let mut actual_sources = manifest.sources.clone();
    actual_sources.sort();
    if result.session_id() != prepared.lease.session_id()
        || result.run_id() != prepared.lease.run_id()
        || result.attempt_id() != prepared.lease.attempt_id()
        || result.lease_generation() != prepared.lease.lease_generation()
        || *result.provider_kind() != prepared.selection.provider_kind()
        || result.provider_model() != prepared.request.model
        || result.request_snapshot() != &prepared.request
        || !result.tool_calls().is_empty()
        || result.usage().runs != 1
        || result.usage().output_tokens == 0
        || manifest.capability != AiEgressCapability::ModelInference
        || manifest.provider_kind != prepared.selection.provider_kind().as_str()
        || manifest.provider_profile_id != prepared.selection.profile_id()
        || manifest.model != prepared.request.model
        || manifest.scope != prepared.scope
        || manifest.session_id != Some(prepared.lease.session_id())
        || manifest.run_id != Some(prepared.lease.run_id())
        || manifest.attachment_count != 0
        || manifest.purpose != crate::provider::CONTEXT_COMPACTION_PURPOSE
        || manifest.estimated_bytes < prepared.estimated_source_bytes
        || manifest.estimated_tokens < prepared.estimated_source_tokens
        || actual_sources != prepared.egress_sources
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(super) fn summary_text(
    events: &[ProviderEvent],
    maximum_bytes: usize,
) -> Result<String, AiError> {
    let mut summary = String::new();
    for event in events {
        match event {
            ProviderEvent::TextDelta { text } => {
                let next = summary
                    .len()
                    .checked_add(text.len())
                    .ok_or(AiError::Conflict)?;
                if next > maximum_bytes {
                    return Err(AiError::Conflict);
                }
                summary.push_str(text);
            }
            ProviderEvent::ResponseStarted { .. }
            | ProviderEvent::Usage { .. }
            | ProviderEvent::ResponseCompleted { .. } => {}
            ProviderEvent::ReasoningSummaryDelta { .. }
            | ProviderEvent::ToolCallStarted { .. }
            | ProviderEvent::ToolArgumentsDelta { .. }
            | ProviderEvent::ToolCallCompleted { .. }
            | ProviderEvent::BuiltinToolStarted { .. }
            | ProviderEvent::BuiltinToolCompleted { .. }
            | ProviderEvent::Citation { .. }
            | ProviderEvent::Unknown { .. } => return Err(AiError::Conflict),
        }
    }
    if summary.trim().is_empty() {
        return Err(AiError::Conflict);
    }
    Ok(summary)
}

pub(super) fn validate_checkpoint_record(
    checkpoint: &AiContextCheckpointRecord,
    session_id: Uuid,
    message_head: i64,
) -> Result<(), AiError> {
    if checkpoint.id.is_nil()
        || checkpoint.session_id != session_id
        || checkpoint.through_sequence <= 0
        || checkpoint.through_sequence > message_head
        || !valid_hash(&checkpoint.source_hash)
        || checkpoint.token_estimate <= 0
        || checkpoint.provider_kind.trim().is_empty()
        || checkpoint.provider_kind.len() > 200
        || checkpoint.provider_model.trim().is_empty()
        || checkpoint.provider_model.len() > 200
    {
        return Err(AiError::PersistenceFailed);
    }
    Ok(())
}

pub(super) fn validate_source_message(
    message: &AiMessageRecord,
    session_id: Uuid,
    expected_sequence: i64,
) -> Result<(), AiError> {
    if message.id.is_nil()
        || message.session_id != session_id
        || message.sequence != expected_sequence
        || !matches!(message.message_role.as_str(), "user" | "assistant")
        || message.completion_state != "complete"
        || message.finalized_at.is_none()
        || message.content_purged_at.is_some()
        || message.protected_preview.is_none()
        || message.block_count <= 0
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(super) fn valid_provenance(
    messages: &[AiContextSourceMessage],
    parent: Option<&StoredParent>,
    through_sequence: i64,
) -> bool {
    let start = parent.map_or(1, |value| value.through_sequence.saturating_add(1));
    messages.iter().enumerate().all(|(offset, message)| {
        message.sequence == start.saturating_add(i64::try_from(offset).unwrap_or(i64::MAX))
            && !message.message_id.is_nil()
            && matches!(message.role.as_str(), "user" | "assistant")
            && !message.block_ids.is_empty()
            && message.block_ids.iter().all(|id| !id.is_nil())
    }) && messages
        .last()
        .is_some_and(|message| message.sequence == through_sequence)
}

pub(crate) fn validate_compaction_route(
    session: &AiSessionRecord,
    provider_kind: &ProviderKind,
    model: &str,
) -> Result<crate::AiSessionExecutionSelection, AiError> {
    let selection = crate::AiSessionExecutionSelection::decode(
        session
            .execution_selection
            .as_deref()
            .ok_or(AiError::SessionExecutionUnbound)?,
    )?;
    if selection.provider_kind() != *provider_kind || selection.model() != model {
        return Err(AiError::Conflict);
    }
    Ok(selection)
}

pub(super) fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = match &lease.principal_reference().kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if session.id != lease.session_id().0
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_kind
        || session.owner_subject != lease.principal_reference().subject
        || lease
            .principal_reference()
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| scope.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn context_source_hash(encoded: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/context-compaction/v1\0");
    hash.update(encoded);
    hex::encode(hash.finalize())
}

pub(super) fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
