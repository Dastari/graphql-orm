//! Run, tool-call, tool-step, and approval validation and terminal-state
//! predicates for ORM session retention.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use crate::AiRunState;
use crate::persistence::{AiApprovalRecord, AiRunStepRecord, AiToolCallRecord};

pub(in crate::orm_session_retention) fn validate_tool_call(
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

pub(in crate::orm_session_retention) fn validate_tool_step(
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

pub(in crate::orm_session_retention) fn validate_approval(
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

pub(in crate::orm_session_retention) fn tool_call_state_is_terminal(state: &str) -> bool {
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

pub(in crate::orm_session_retention) fn run_state_is_retention_closed(state: AiRunState) -> bool {
    state.is_terminal() || state == AiRunState::RecoveryRequired
}

pub(in crate::orm_session_retention) fn tool_call_result_required(state: &str) -> bool {
    matches!(
        state,
        "completed"
            | "control_blocked"
            | "execution_failed"
            | "egress_denied"
            | "egress_audit_failed"
    )
}

pub(in crate::orm_session_retention) fn approval_state_is_terminal(state: &str) -> bool {
    matches!(state, "consumed" | "denied" | "expired" | "revoked")
}

pub(in crate::orm_session_retention) fn tool_approval_states_match(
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
