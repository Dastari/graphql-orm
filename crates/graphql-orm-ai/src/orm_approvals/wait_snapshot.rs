use agql_auth::PrincipalReference;
use time::{Duration, OffsetDateTime};

use crate::orm_runs::{
    PreparedApprovalWaitCancellation, PreparedApprovalWaitOutcome, coordinator_checkpoint_hash,
    validate_worker_id,
};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiRunAttemptOutcomeRecord, AiRunCheckpointRecord, AiRunRecord, AiRunStepRecord,
    AiSessionRecord, AiToolCallRecord,
};
use crate::{AiApprovalBinding, AiApprovalState, AiRunId};

use super::binding::valid_safe_reference;
use super::wait_policy::AiApprovalWaitReconciliationReport;

pub(super) struct ApprovalWaitSnapshot {
    pub(super) run: AiRunRecord,
    pub(super) session: Option<AiSessionRecord>,
    pub(super) calls: Vec<AiToolCallRecord>,
    pub(super) call: Option<AiToolCallRecord>,
    pub(super) step: Option<AiRunStepRecord>,
    pub(super) approval: Option<AiApprovalRecord>,
    pub(super) checkpoint: Option<AiRunCheckpointRecord>,
    pub(super) parked_checkpoint: Option<AiRunCheckpointRecord>,
    pub(super) attempt_outcome: Option<AiRunAttemptOutcomeRecord>,
    pub(super) reservation: Option<AiBudgetReservationRecord>,
    pub(super) native_candidate: Option<AiNativeApprovalCandidateRecord>,
    pub(super) native_linkage_valid: bool,
    /// Whether a row that a complete wait has was not found. It may exist and
    /// be hidden from this worker.
    pub(super) linked_row_missing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ApprovalWaitReportKind {
    Denied,
    Revoked,
    Expired,
    Policy,
    Delegated,
    RecoveryRequired,
}

impl AiApprovalWaitReconciliationReport {
    pub(super) fn record(&mut self, kind: ApprovalWaitReportKind) {
        match kind {
            ApprovalWaitReportKind::Denied => self.cancelled_denied += 1,
            ApprovalWaitReportKind::Revoked => self.cancelled_revoked += 1,
            ApprovalWaitReportKind::Expired => self.cancelled_expired += 1,
            ApprovalWaitReportKind::Policy => self.cancelled_policy += 1,
            ApprovalWaitReportKind::Delegated => self.cancelled_delegated += 1,
            ApprovalWaitReportKind::RecoveryRequired => self.recovery_required += 1,
        }
    }
}

pub(super) fn wait_cancellation(
    snapshot: &ApprovalWaitSnapshot,
    next_approval_state: Option<String>,
    call_state: &str,
) -> PreparedApprovalWaitCancellation {
    PreparedApprovalWaitCancellation {
        call: snapshot
            .call
            .clone()
            .expect("valid approval linkage has a tool call"),
        step: snapshot
            .step
            .clone()
            .expect("valid approval linkage has a run step"),
        approval: snapshot
            .approval
            .clone()
            .expect("valid approval linkage has an approval"),
        checkpoint: snapshot
            .checkpoint
            .clone()
            .expect("valid approval linkage has a checkpoint"),
        parked_checkpoint: snapshot.parked_checkpoint.clone(),
        attempt_outcome: snapshot.attempt_outcome.clone(),
        next_approval_state,
        call_state: call_state.to_owned(),
    }
}

/// Closes a wait whose stored principal reference is delegated or sessionless
/// with [`crate::principal_projection::DELEGATED_REFERENCE_CODE`]. A live
/// approval is expired so it can never be consumed; a malformed or already
/// claimed graph is closed for operator recovery as usual.
pub(super) fn delegated_wait_outcome(
    snapshot: &ApprovalWaitSnapshot,
    linkage_valid: bool,
    approval_state: Option<AiApprovalState>,
) -> (
    PreparedApprovalWaitOutcome,
    &'static str,
    Option<String>,
    ApprovalWaitReportKind,
) {
    let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
    let (call_state, next_approval_state) = match approval_state {
        Some(AiApprovalState::Denied) if linkage_valid => ("approval_denied", None),
        Some(AiApprovalState::Revoked) if linkage_valid => ("approval_revoked", None),
        Some(AiApprovalState::Expired) if linkage_valid => ("approval_expired", None),
        Some(AiApprovalState::Pending | AiApprovalState::Approved) if linkage_valid => {
            ("approval_expired", Some("expired".to_owned()))
        }
        _ => {
            return (
                PreparedApprovalWaitOutcome::RecoveryRequired {
                    approval_id: snapshot.approval.as_ref().map(|approval| approval.id),
                    tool_call_id: snapshot.call.as_ref().map(|call| call.id),
                },
                code,
                None,
                ApprovalWaitReportKind::RecoveryRequired,
            );
        }
    };
    (
        PreparedApprovalWaitOutcome::Cancelled(Box::new(wait_cancellation(
            snapshot,
            next_approval_state,
            call_state,
        ))),
        code,
        None,
        ApprovalWaitReportKind::Delegated,
    )
}

pub(super) fn approval_wait_linkage_is_valid(
    snapshot: &ApprovalWaitSnapshot,
    principal_reference: Option<&PrincipalReference>,
) -> bool {
    let (
        Some(session),
        Some(call),
        Some(step),
        Some(approval),
        Some(checkpoint),
        Some(reservation),
    ) = (
        snapshot.session.as_ref(),
        snapshot.call.as_ref(),
        snapshot.step.as_ref(),
        snapshot.approval.as_ref(),
        snapshot.checkpoint.as_ref(),
        snapshot.reservation.as_ref(),
    )
    else {
        return false;
    };
    let parked_checkpoint = snapshot.parked_checkpoint.as_ref();
    let attempt_id = match (snapshot.run.attempt_id, parked_checkpoint) {
        (Some(attempt_id), None) => attempt_id,
        (None, Some(checkpoint)) => checkpoint.attempt_id,
        _ => return false,
    };
    // The graph of the wait belongs to the generation that requested the
    // approval. The run of a parked wait has a later one after claims that were
    // given back unused.
    let wait_generation = parked_checkpoint.map_or(snapshot.run.lease_generation, |parked| {
        parked.lease_generation
    });
    let Some(provider_response_id) = checkpoint
        .provider_response_id
        .as_deref()
        .filter(|value| valid_safe_reference(value))
    else {
        return false;
    };
    let Some(budget_reservation_id) = checkpoint.budget_reservation_id else {
        return false;
    };
    let Some(protected_state) = checkpoint.protected_state.as_ref().filter(|state| {
        serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
    }) else {
        return false;
    };
    let expected_hash = coordinator_checkpoint_hash(
        AiRunId(snapshot.run.id),
        attempt_id,
        wait_generation,
        checkpoint.id,
        &checkpoint.checkpoint_kind,
        &reservation.provider_kind,
        &reservation.provider_model,
        Some(provider_response_id),
        budget_reservation_id,
        protected_state,
    );
    let parked_graph_valid = match parked_checkpoint {
        Some(parked) => {
            let Some(parked_state) = parked.protected_state.as_ref().filter(|state| {
                serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
            }) else {
                return false;
            };
            let parked_hash = coordinator_checkpoint_hash(
                AiRunId(snapshot.run.id),
                attempt_id,
                wait_generation,
                parked.id,
                &parked.checkpoint_kind,
                &reservation.provider_kind,
                &reservation.provider_model,
                Some(provider_response_id),
                budget_reservation_id,
                parked_state,
            );
            let Some(outcome) = snapshot.attempt_outcome.as_ref() else {
                return false;
            };
            snapshot.run.attempt_id.is_none()
                && snapshot.run.lease_owner.is_none()
                && snapshot.run.lease_expires_at.is_none()
                && snapshot.run.lease_heartbeat_at.is_none()
                && snapshot.run.error_code.as_deref() == Some("approval_wait_parked")
                && snapshot.run.latest_checkpoint_id == Some(parked.id)
                && parked.run_id == snapshot.run.id
                && parked.attempt_id == attempt_id
                && parked.lease_generation <= snapshot.run.lease_generation
                && parked.lease_generation > 0
                && parked.checkpoint_kind == "approval_wait_parked"
                && parked.provider_response_id.as_deref() == Some(provider_response_id)
                && parked.budget_reservation_id == Some(budget_reservation_id)
                && parked.assistant_message_id.is_none()
                && parked_hash.is_ok_and(|expected| parked.checkpoint_hash == expected)
                && outcome.run_id == snapshot.run.id
                && outcome.attempt_id == attempt_id
                && outcome.lease_generation == wait_generation
                && outcome.final_state == crate::AiRunState::WaitingApproval.as_str()
                && outcome.outcome_code == "approval_wait_parked"
                && outcome.provider_response_id.as_deref() == Some(provider_response_id)
        }
        None => {
            snapshot.run.attempt_id == Some(attempt_id)
                && snapshot
                    .run
                    .lease_owner
                    .as_deref()
                    .is_some_and(|worker| validate_worker_id(worker).is_ok())
                && snapshot.run.lease_expires_at.is_some()
                && snapshot.run.lease_heartbeat_at.is_some()
                && snapshot.run.error_code.is_none()
                && snapshot.run.latest_checkpoint_id == Some(checkpoint.id)
                && snapshot.attempt_outcome.is_none()
        }
    };
    let native_source =
        checkpoint.checkpoint_kind == crate::orm_runs::native_checkpoints::SOURCE_KIND;
    if native_source {
        if !snapshot.native_linkage_valid || parked_checkpoint.is_none() {
            return false;
        }
    } else if snapshot.native_candidate.is_some() {
        return false;
    }
    let relevant_calls = snapshot
        .calls
        .iter()
        .filter(|candidate| {
            candidate.lease_generation == wait_generation
                && candidate.provider_response_id.as_deref() == Some(provider_response_id)
                && candidate.budget_reservation_id == Some(budget_reservation_id)
        })
        .collect::<Vec<_>>();
    let approval_principal_matches = match principal_reference {
        Some(principal_reference) => {
            approval.principal_subject == principal_reference.subject
                && approval.principal_reference_fingerprint
                    == AiApprovalBinding::principal_fingerprint(principal_reference)
        }
        None => {
            session.state == "deleting"
                && session.deleted_at.is_some()
                && approval.principal_subject == session.owner_subject
        }
    };
    snapshot.calls.len() < 4_097
        && snapshot.run.state == crate::AiRunState::WaitingApproval.as_str()
        && snapshot.run.lease_generation > 0
        && parked_graph_valid
        && checkpoint.run_id == snapshot.run.id
        && checkpoint.attempt_id == attempt_id
        && checkpoint.lease_generation == wait_generation
        && (native_source || checkpoint.checkpoint_kind == "provider_turn_persisted")
        && checkpoint.assistant_message_id.is_none()
        && expected_hash.is_ok_and(|expected_hash| checkpoint.checkpoint_hash == expected_hash)
        && reservation.id == budget_reservation_id
        && reservation.scope_kind == session.scope_kind
        && reservation.scope_id == session.scope_id
        && reservation.tenant_id == session.tenant_id
        && reservation.principal_kind == session.owner_principal_kind
        && reservation.principal_subject == session.owner_subject
        && reservation.session_id == session.id
        && reservation.run_id == snapshot.run.id
        && reservation.attempt_id == attempt_id
        && reservation.lease_generation == wait_generation
        && reservation.state == "committed"
        && reservation.actual_runs == Some(1)
        && reservation.reconciled_at.is_some()
        && (native_source || (relevant_calls.len() == 1 && relevant_calls[0].id == call.id))
        && call.run_id == snapshot.run.id
        && call.lease_generation == wait_generation
        && call.provider_kind.as_deref() == Some(reservation.provider_kind.as_str())
        && call.provider_model.as_deref() == Some(reservation.provider_model.as_str())
        && call.provider_response_id.as_deref() == Some(provider_response_id)
        && call.budget_reservation_id == Some(budget_reservation_id)
        && (native_source || call.tool_call_index == 0)
        && call.state == ToolCallState::WaitingApproval.as_str()
        && call.completed_at.is_none()
        && call.protected_result.is_none()
        && call.approval_id == Some(approval.id)
        && call.risk != "read_only"
        && step.id == call.id
        && step.run_id == snapshot.run.id
        && step.lease_generation == wait_generation
        && step.step_kind == "application_tool"
        && step.state == "running"
        && step.finished_at.is_none()
        && approval.tool_call_id == call.id
        && approval.session_id == session.id
        && approval_principal_matches
        && approval.argument_hash == call.argument_hash
        && approval.tool_fingerprint == call.tool_fingerprint
        && approval.maximum_uses == 1
        && approval.consumed_uses == 0
        && approval.consumed_at.is_none()
}

pub(super) fn approval_wait_cutoff_reached(
    created_at: i64,
    now: OffsetDateTime,
    maximum_pending_duration: Duration,
) -> bool {
    created_at
        .checked_add(maximum_pending_duration.whole_seconds())
        .is_none_or(|cutoff| cutoff <= now.unix_timestamp())
}
