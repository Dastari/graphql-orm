use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use super::support::MAXIMUM_RETENTION_SECONDS;
use crate::persisted_state::{
    AttachmentArtifactCleanupState, AttachmentProcessingState, AttachmentQuarantineState,
};
use crate::persistence::{
    AiApprovalRecord, AiAttachmentArtifactRecord, AiAttachmentRecord, AiMessageRecord,
    AiProposalItemRecord, AiProposalRecord, AiRetentionPolicyRecord, AiRunStepRecord,
    AiSessionRecord, AiToolCallRecord,
};
use crate::{AiError, AiRunState, AiScope};

pub(super) fn validate_cursor(cursor: Option<&str>) -> Result<(), AiError> {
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

pub(super) fn validate_message(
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

pub(super) fn validate_proposal(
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

pub(super) fn validate_proposal_item(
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

pub(super) fn proposal_state_is_terminal(proposal: &AiProposalRecord, now: i64) -> bool {
    matches!(proposal.state.as_str(), "rejected" | "applied" | "expired")
        || (proposal.state == "pending_review"
            && proposal
                .expires_at
                .is_some_and(|expires_at| expires_at <= now))
}

pub(super) fn validate_tool_call(
    call: &AiToolCallRecord,
    run_ids: &[Uuid],
) -> Result<(), OrmPublicError> {
    if call.id.is_nil()
        || call.run_id.is_nil()
        || !run_ids.contains(&call.run_id)
        || call.provider_call_key.trim().is_empty()
        || call.provider_call_key.len() > 1_024
        || call.provider_call_id.trim().is_empty()
        || call.provider_call_id.len() > 1_024
        || call
            .provider_kind
            .as_ref()
            .is_none_or(|value| value.trim().is_empty() || value.len() > 128)
        || call
            .provider_model
            .as_ref()
            .is_none_or(|value| value.trim().is_empty() || value.len() > 512)
        || call.provider_turn_index < 0
        || call.tool_call_index < 0
        || call.tool_id.trim().is_empty()
        || call.tool_id.len() > 512
        || call.tool_fingerprint.trim().is_empty()
        || call.tool_fingerprint.len() > 512
        || call.argument_hash.trim().is_empty()
        || call.argument_hash.len() > 512
        || call.risk.trim().is_empty()
        || call.risk.len() > 128
        || call.lease_generation < 0
        || call.state.trim().is_empty()
        || call.state.len() > 128
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn validate_tool_step(
    step: &AiRunStepRecord,
    call: &AiToolCallRecord,
) -> Result<(), OrmPublicError> {
    if step.id != call.id
        || step.run_id != call.run_id
        || !matches!(
            step.step_kind.as_str(),
            "application_tool" | "subscription_wait"
        )
        || step.state != call.state
        || step.lease_generation != call.lease_generation
        || step.started_at.is_none()
        || step.finished_at.is_none()
        || call.completed_at.is_none()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn validate_approval(
    approval: &AiApprovalRecord,
    session_id: Uuid,
) -> Result<(), OrmPublicError> {
    let consumption_shape_is_valid = if approval.state == "consumed" {
        approval.consumed_uses == 1 && approval.consumed_at.is_some()
    } else {
        approval.consumed_uses == 0 && approval.consumed_at.is_none()
    };
    if approval.id.is_nil()
        || approval.tool_call_id.is_nil()
        || approval.session_id != session_id
        || approval.principal_subject.trim().is_empty()
        || approval.principal_subject.len() > 512
        || approval.principal_reference_fingerprint.trim().is_empty()
        || approval.principal_reference_fingerprint.len() > 512
        || approval.argument_hash.trim().is_empty()
        || approval.argument_hash.len() > 512
        || approval.tool_fingerprint.trim().is_empty()
        || approval.tool_fingerprint.len() > 512
        || approval.binding_hash.trim().is_empty()
        || approval.binding_hash.len() > 512
        || approval.action_preview_hash.trim().is_empty()
        || approval.action_preview_hash.len() > 512
        || approval.maximum_uses != 1
        || !(0..=1).contains(&approval.consumed_uses)
        || !consumption_shape_is_valid
        || !matches!(
            approval.state.as_str(),
            "pending"
                | "approved"
                | "resume_claimed"
                | "denied"
                | "expired"
                | "revoked"
                | "consumed"
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn tool_call_state_is_terminal(state: &str) -> bool {
    matches!(
        state,
        "completed"
            | "cancelled"
            | "control_blocked"
            | "execution_failed"
            | "egress_denied"
            | "egress_audit_failed"
            | "approval_denied"
            | "approval_revoked"
            | "approval_expired"
            | "recovery_required"
    )
}

pub(super) fn run_state_is_retention_closed(state: AiRunState) -> bool {
    state.is_terminal() || state == AiRunState::RecoveryRequired
}

pub(super) fn tool_call_result_required(state: &str) -> bool {
    matches!(
        state,
        "completed"
            | "control_blocked"
            | "execution_failed"
            | "egress_denied"
            | "egress_audit_failed"
    )
}

pub(super) fn approval_state_is_terminal(state: &str) -> bool {
    matches!(state, "consumed" | "denied" | "expired" | "revoked")
}

pub(super) fn tool_approval_states_match(
    call: &AiToolCallRecord,
    approval: Option<&AiApprovalRecord>,
) -> bool {
    match approval.map(|approval| approval.state.as_str()) {
        None => !matches!(
            call.state.as_str(),
            "approval_denied" | "approval_revoked" | "approval_expired"
        ),
        Some("consumed") => matches!(
            call.state.as_str(),
            "completed" | "execution_failed" | "egress_denied" | "egress_audit_failed"
        ),
        Some("denied") => call.state == "approval_denied",
        Some("revoked") => call.state == "approval_revoked",
        Some("expired") => call.state == "approval_expired",
        Some(_) => false,
    }
}

pub(crate) fn validate_attachment(
    attachment: &AiAttachmentRecord,
    session_id: Uuid,
) -> Result<(), OrmPublicError> {
    if attachment.id.is_nil()
        || attachment.session_id != session_id
        || attachment.message_id.is_some_and(|id| id.is_nil())
        || attachment.owner_principal_kind.trim().is_empty()
        || attachment.owner_subject.trim().is_empty()
        || attachment.safe_filename.trim().is_empty()
        || attachment.safe_filename.len() > 1_024
        || attachment.quarantine_state.trim().is_empty()
        || attachment.scan_state.trim().is_empty()
        || attachment.processing_state.trim().is_empty()
        || attachment
            .cleanup_generation
            .is_some_and(|value| value <= 0)
        || attachment
            .cleanup_retry_count
            .is_some_and(|value| value < 0)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(crate) fn validate_attachment_artifact(
    artifact: &AiAttachmentArtifactRecord,
    attachment_id: Uuid,
) -> Result<(), OrmPublicError> {
    let cleanup_state = artifact
        .cleanup_state
        .as_deref()
        .and_then(AttachmentArtifactCleanupState::from_persisted);
    if artifact.id.is_nil()
        || artifact.attachment_id != attachment_id
        || artifact.artifact_kind.trim().is_empty()
        || artifact.artifact_kind.len() > 128
        || artifact.artifact_kind.chars().any(char::is_control)
        || artifact.byte_count < 0
        || artifact.blob_reference.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 4_096 || value.chars().any(char::is_control)
        })
        || artifact.provider_reference.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 4_096 || value.chars().any(char::is_control)
        })
        || artifact.provider_reference.is_some() != artifact.provider_kind.is_some()
        || artifact.provider_reference.is_some() != artifact.provider_profile_id.is_some()
        || artifact.provider_kind.as_deref().is_some_and(|value| {
            !matches!(
                value,
                "openai"
                    | "anthropic"
                    | "xai"
                    | "ollama"
                    | "openai_compatible"
                    | "local_harness"
                    | "chat_completions"
            )
        })
        || artifact.provider_profile_id.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 200 || value.chars().any(char::is_control)
        })
        || artifact
            .cleanup_generation
            .is_some_and(|generation| generation <= 0)
        || artifact
            .cleanup_retry_count
            .is_some_and(|retry_count| retry_count < 0)
        || artifact
            .provider_delete_attempts
            .is_some_and(|count| count <= 0)
        || artifact.provider_delete_requested_at.is_some()
            != artifact.provider_delete_attempts.is_some()
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupUnconfirmed)
            && artifact.provider_delete_attempts.is_none())
        || (artifact.provider_expires_at.is_some() && artifact.provider_reference.is_none())
        || (artifact.cleanup_state.is_some() && cleanup_state.is_none())
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupRequired)
            && (artifact.deleted_at.is_some()
                || artifact.cleanup_lease_expires_at.is_some()
                || artifact.cleanup_next_attempt_at.is_some()))
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupInProgress)
            && (artifact.deleted_at.is_some()
                || artifact.cleanup_generation.is_none()
                || artifact.cleanup_lease_expires_at.is_none()
                || artifact.cleanup_next_attempt_at.is_some()))
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupBackoff)
            && (artifact.deleted_at.is_some()
                || artifact.cleanup_generation.is_none()
                || artifact.cleanup_lease_expires_at.is_some()
                || artifact
                    .cleanup_retry_count
                    .is_none_or(|retry_count| retry_count <= 0)
                || artifact.cleanup_next_attempt_at.is_none()))
        || (cleanup_state == Some(AttachmentArtifactCleanupState::Complete)
            && (artifact.provider_kind.is_some()
                || artifact.provider_profile_id.is_some()
                || artifact.provider_reference.is_some()))
        || (matches!(
            cleanup_state,
            Some(
                AttachmentArtifactCleanupState::Complete
                    | AttachmentArtifactCleanupState::CleanupUnconfirmed
            )
        ) && (artifact.blob_reference.is_some()
            || artifact.protected_content.is_some()
            || artifact.provider_expires_at.is_some()
            || artifact.deleted_at.is_none()
            || artifact.cleanup_generation.is_none()
            || artifact.cleanup_lease_expires_at.is_some()
            || artifact.cleanup_next_attempt_at.is_some()))
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn attachment_artifact_ready_for_metadata_delete(
    artifact: &AiAttachmentArtifactRecord,
) -> bool {
    matches!(
        artifact
            .cleanup_state
            .as_deref()
            .and_then(AttachmentArtifactCleanupState::from_persisted),
        Some(
            AttachmentArtifactCleanupState::Complete
                | AttachmentArtifactCleanupState::CleanupUnconfirmed
        )
    ) && artifact
        .cleanup_generation
        .is_some_and(|generation| generation > 0)
        && artifact.blob_reference.is_none()
        && artifact.protected_content.is_none()
        && artifact.provider_kind.is_none()
        && artifact.provider_profile_id.is_none()
        && artifact.provider_reference.is_none()
        && artifact.provider_expires_at.is_none()
        && artifact.cleanup_lease_expires_at.is_none()
        && artifact.cleanup_next_attempt_at.is_none()
        && artifact.deleted_at.is_some()
}

pub(super) fn attachment_artifact_cleanup_pending(artifact: &AiAttachmentArtifactRecord) -> bool {
    matches!(
        artifact
            .cleanup_state
            .as_deref()
            .and_then(AttachmentArtifactCleanupState::from_persisted),
        Some(
            AttachmentArtifactCleanupState::CleanupRequired
                | AttachmentArtifactCleanupState::CleanupInProgress
                | AttachmentArtifactCleanupState::CleanupBackoff
        )
    )
}

pub(super) fn attachment_ready_for_metadata_delete(attachment: &AiAttachmentRecord) -> bool {
    attachment.deleted_at.is_some()
        && attachment.cleanup_generation.is_some_and(|value| value > 0)
        && attachment.blob_reference.is_none()
        && attachment.quarantine_blob_reference.is_none()
        && attachment.upload_token_hash.is_none()
        && attachment.processing_state == AttachmentProcessingState::Complete.as_str()
        && attachment.processing_expires_at.is_none()
        && attachment.cleanup_lease_expires_at.is_none()
        && attachment.cleanup_next_attempt_at.is_none()
        && matches!(
            AttachmentQuarantineState::from_persisted(&attachment.quarantine_state),
            Some(
                AttachmentQuarantineState::Deleted
                    | AttachmentQuarantineState::Expired
                    | AttachmentQuarantineState::Failed
            )
        )
}

pub(crate) fn attachment_retention_cleanup_pending(attachment: &AiAttachmentRecord) -> bool {
    attachment.quarantine_state == AttachmentQuarantineState::Deleting.as_str()
        && matches!(
            AttachmentProcessingState::from_persisted(&attachment.processing_state),
            Some(
                AttachmentProcessingState::RetentionCleanupRequired
                    | AttachmentProcessingState::CleanupInProgress
                    | AttachmentProcessingState::CleanupBackoff
            )
        )
}

pub(super) fn attachment_cleanup_pending(attachment: &AiAttachmentRecord) -> bool {
    attachment_retention_cleanup_pending(attachment)
        || attachment.quarantine_state == AttachmentQuarantineState::Deleting.as_str()
        || matches!(
            AttachmentProcessingState::from_persisted(&attachment.processing_state),
            Some(
                AttachmentProcessingState::CleanupRequired
                    | AttachmentProcessingState::CleanupInProgress
                    | AttachmentProcessingState::CleanupBackoff
                    | AttachmentProcessingState::Deleting
            )
        )
}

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
