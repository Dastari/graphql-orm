//! Run, tool-call, tool-step, and approval validation and terminal-state
//! predicates for ORM session retention.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use crate::AiRunState;
use crate::orm_support::reference_principal_kind;
use crate::persistence::{
    AiApprovalRecord, AiRunRecord, AiRunStepRecord, AiSessionRecord, AiToolCallRecord,
};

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
            // A subscription wait that closed as failed.
            | "failed"
            | "recovery_required"
    )
}

pub(in crate::orm_session_retention) fn run_state_is_retention_closed(state: AiRunState) -> bool {
    state.is_terminal() || state == AiRunState::RecoveryRequired
}

pub(in crate::orm_session_retention) fn run_owner_matches_session(
    run: &AiRunRecord,
    session: &AiSessionRecord,
) -> bool {
    match serde_json::from_value::<PrincipalReference>(run.principal_reference.clone()) {
        Ok(reference) => {
            reference_principal_kind(&reference) == session.owner_principal_kind
                && reference.subject == session.owner_subject
                && reference
                    .tenant_id
                    .as_ref()
                    .is_none_or(|tenant_id| session.tenant_id.as_ref() == Some(tenant_id))
        }
        // An unreadable legacy/damaged principal reference on a deleting
        // session does not prove two different owners (#1531); a readable one
        // that disagrees with the session owner always refuses (#1532).
        Err(_) => true,
    }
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

pub(in crate::orm_session_retention) fn tool_call_result_shape_valid(
    state: &str,
    has_result: bool,
) -> bool {
    if tool_call_result_required(state) {
        has_result
    } else if matches!(state, "cancelled" | "recovery_required") {
        // Interrupted calls may already have retained protected output before
        // closing as cancelled or recovery_required.
        true
    } else {
        !has_result
    }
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
            "completed"
                | "execution_failed"
                | "egress_denied"
                | "egress_audit_failed"
                | "cancelled"
                | "recovery_required"
        ),
        Some("denied") => matches!(
            call.state.as_str(),
            "approval_denied" | "cancelled" | "recovery_required"
        ),
        Some("revoked") => matches!(
            call.state.as_str(),
            "approval_revoked" | "cancelled" | "recovery_required"
        ),
        Some("expired") => matches!(
            call.state.as_str(),
            "approval_expired" | "cancelled" | "recovery_required"
        ),
        Some(_) => false,
    }
}
