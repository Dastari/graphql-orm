//! Reconciliation of approval waits that closed without a grant.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::{persisted_state, valid_provider_reference, valid_safe_code};
use crate::orm_runs::{
    OrmAiRunService, PreparedApprovalWaitCancellation, PreparedApprovalWaitOutcome,
    PreparedApprovalWaitReconciliation, append_terminal_run_event_with_filtering, canonical_second,
    coordinator_checkpoint_hash, exact_state, native_checkpoints, validate_worker_id,
};
use crate::orm_support::{map_transaction, session_is_deleting};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiBudgetReservationRecord,
    AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiAuditEventRecordInput,
    CreateAiRunAttemptOutcomeRecordInput, CreateAiSessionEventRecordInput,
    UpdateAiApprovalRecordInput, UpdateAiRunRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiSessionRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiError, AiRunId, AiRunState, AiSessionWakeup};

impl OrmAiRunService {
    pub(crate) async fn reconcile_approval_wait(
        &self,
        reconciliation: PreparedApprovalWaitReconciliation,
    ) -> Result<(), AiError> {
        validate_worker_id(&reconciliation.worker_id)?;
        if !valid_safe_code(&reconciliation.outcome_code)
            || reconciliation
                .policy_version
                .as_deref()
                .is_some_and(|value| {
                    value.trim().is_empty()
                        || value.len() > 1_024
                        || value.chars().any(char::is_control)
                })
        {
            return Err(AiError::InvalidInput(
                "invalid approval-wait reconciliation".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .reconcile_approval_wait_once(reconciliation.clone(), now)
                .await
            {
                Ok(()) => return Ok(()),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "approval wait reconciliation preserves the ORM failure for replay of the full fenced operation"
    )]
    async fn reconcile_approval_wait_once(
        &self,
        reconciliation: PreparedApprovalWaitReconciliation,
        now: OffsetDateTime,
    ) -> Result<(), TransactionError> {
        let database = self.database.clone();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let terminal_outcome_code = reconciliation.outcome_code.clone();
                    let current = tx
                        .find_by_id::<AiRunRecord>(&reconciliation.expected_run.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current != reconciliation.expected_run
                        || persisted_state(&current)? != AiRunState::WaitingApproval
                        || current.lease_generation <= 0
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let parked_wait = current.attempt_id.is_none()
                        && current.lease_owner.is_none()
                        && current.lease_expires_at.is_none()
                        && current.lease_heartbeat_at.is_none()
                        && current.error_code.as_deref() == Some("approval_wait_parked")
                        && current.latest_checkpoint_id.is_some();
                    let active_wait = current.attempt_id.is_some()
                        && current
                            .lease_owner
                            .as_deref()
                            .is_some_and(|owner| validate_worker_id(owner).is_ok())
                        && current.lease_expires_at.is_some()
                        && current.lease_heartbeat_at.is_some()
                        && current.error_code.is_none();
                    if !parked_wait && !active_wait {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let active_attempt = active_wait
                        .then(|| {
                            let attempt_id = current
                                .attempt_id
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            let worker_id = current
                                .lease_owner
                                .clone()
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            Ok::<_, OrmPublicError>((attempt_id, worker_id))
                        })
                        .transpose()?;
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&current.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.owner_principal_kind != reconciliation.expected_owner_principal_kind
                        || session.owner_subject != reconciliation.expected_owner_subject
                        || session.scope_kind != reconciliation.expected_scope_kind
                        || session.scope_id != reconciliation.expected_scope_id
                        || session.tenant_id != reconciliation.expected_tenant_id
                        || (reconciliation.requires_deleting_session
                            && !session_is_deleting(&session))
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }

                    let (
                        final_state,
                        approval_id,
                        tool_call_id,
                        provider_response_id,
                        audit_outcome,
                    ) = match reconciliation.outcome {
                        PreparedApprovalWaitOutcome::Cancelled(cancellation) => {
                            let PreparedApprovalWaitCancellation {
                                call,
                                step,
                                approval,
                                checkpoint,
                                parked_checkpoint,
                                attempt_outcome,
                                next_approval_state,
                                call_state,
                            } = *cancellation;
                            let current_call = tx
                                .find_by_id::<AiToolCallRecord>(&call.id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            let current_step = tx
                                .find_by_id::<AiRunStepRecord>(&step.id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            let current_approval = tx
                                .find_by_id::<AiApprovalRecord>(&approval.id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            let current_checkpoint = tx
                                .query::<AiRunCheckpointRecord>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    id: Some(UuidFilter {
                                        eq: Some(checkpoint.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_one()
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            let current_parked_checkpoint = match parked_checkpoint.as_ref() {
                                Some(parked) => Some(
                                    tx.query::<AiRunCheckpointRecord>()
                                        .filter(AiRunCheckpointRecordWhereInput {
                                            id: Some(UuidFilter {
                                                eq: Some(parked.id),
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        })
                                        .internal_limit(1)
                                        .fetch_one()
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(OrmPublicError::not_found)?,
                                ),
                                None => None,
                            };
                            let current_attempt_outcome = match attempt_outcome.as_ref() {
                                Some(outcome) => Some(
                                    tx.query::<AiRunAttemptOutcomeRecord>()
                                        .filter(AiRunAttemptOutcomeRecordWhereInput {
                                            attempt_id: Some(UuidFilter {
                                                eq: Some(outcome.attempt_id),
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        })
                                        .internal_limit(1)
                                        .fetch_one()
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(OrmPublicError::not_found)?,
                                ),
                                None => None,
                            };
                            if current_call != call
                                || current_step != step
                                || current_approval != approval
                                || current_checkpoint != checkpoint
                                || current_parked_checkpoint != parked_checkpoint
                                || current_attempt_outcome != attempt_outcome
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            let provider_response_id = checkpoint
                                .provider_response_id
                                .as_deref()
                                .filter(|value| valid_provider_reference(value))
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let budget_reservation_id = checkpoint
                                .budget_reservation_id
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let protected_state = checkpoint
                                .protected_state
                                .as_ref()
                                .filter(|state| {
                                    serde_json::to_vec(state)
                                        .is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
                                })
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let reservation = tx
                                .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            let deleting_session =
                                session.state == "deleting" && session.deleted_at.is_some();
                            let principal_reference: Option<PrincipalReference> =
                                match serde_json::from_value(current.principal_reference.clone()) {
                                    Ok(reference) => Some(reference),
                                    Err(_) if deleting_session => None,
                                    Err(_) => {
                                        return Err(OrmPublicError::new(
                                            OrmErrorCode::InternalError,
                                        ));
                                    }
                                };
                            let principal_fingerprint = principal_reference
                                .as_ref()
                                .map(|reference| {
                                    serde_json::to_vec(reference)
                                        .map(|bytes| hex::encode(Sha256::digest(bytes)))
                                        .map_err(|_| {
                                            OrmPublicError::new(OrmErrorCode::InternalError)
                                        })
                                })
                                .transpose()?;
                            let expected_hash = coordinator_checkpoint_hash(
                                AiRunId(current.id),
                                checkpoint.attempt_id,
                                checkpoint.lease_generation,
                                checkpoint.id,
                                &checkpoint.checkpoint_kind,
                                &reservation.provider_kind,
                                &reservation.provider_model,
                                Some(provider_response_id),
                                budget_reservation_id,
                                protected_state,
                            )
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let calls = tx
                                .query::<AiToolCallRecord>()
                                .filter(AiToolCallRecordWhereInput {
                                    run_id: Some(UuidFilter {
                                        eq: Some(current.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(4_097)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            let relevant = calls
                                .iter()
                                .filter(|candidate| {
                                    candidate.lease_generation == checkpoint.lease_generation
                                        && candidate.provider_response_id.as_deref()
                                            == Some(provider_response_id)
                                        && candidate.budget_reservation_id
                                            == Some(budget_reservation_id)
                                })
                                .collect::<Vec<_>>();
                            let approval_state_is_terminal =
                                matches!(approval.state.as_str(), "denied" | "revoked" | "expired")
                                    && next_approval_state.is_none();
                            let approval_state_expires =
                                matches!(approval.state.as_str(), "pending" | "approved")
                                    && next_approval_state.as_deref() == Some("expired");
                            let parked_graph_valid =
                                match (parked_checkpoint.as_ref(), attempt_outcome.as_ref()) {
                                    (Some(parked), Some(outcome)) => {
                                        let Some(parked_state) = parked.protected_state.as_ref()
                                        else {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::InternalError,
                                            ));
                                        };
                                        let parked_hash = coordinator_checkpoint_hash(
                                            AiRunId(current.id),
                                            checkpoint.attempt_id,
                                            checkpoint.lease_generation,
                                            parked.id,
                                            &parked.checkpoint_kind,
                                            &reservation.provider_kind,
                                            &reservation.provider_model,
                                            Some(provider_response_id),
                                            budget_reservation_id,
                                            parked_state,
                                        )
                                        .map_err(|_| {
                                            OrmPublicError::new(OrmErrorCode::InternalError)
                                        })?;
                                        parked_wait
                                            && current.latest_checkpoint_id == Some(parked.id)
                                            && parked.run_id == current.id
                                            && parked.attempt_id == checkpoint.attempt_id
                                            && parked.lease_generation
                                                == checkpoint.lease_generation
                                            && parked.checkpoint_kind == "approval_wait_parked"
                                            && parked.provider_response_id
                                                == checkpoint.provider_response_id
                                            && parked.budget_reservation_id
                                                == checkpoint.budget_reservation_id
                                            && parked.assistant_message_id.is_none()
                                            && parked.checkpoint_hash == parked_hash
                                            && outcome.run_id == current.id
                                            && outcome.attempt_id == checkpoint.attempt_id
                                            && outcome.lease_generation
                                                == checkpoint.lease_generation
                                            && outcome.final_state
                                                == AiRunState::WaitingApproval.as_str()
                                            && outcome.outcome_code == "approval_wait_parked"
                                            && outcome.provider_response_id
                                                == checkpoint.provider_response_id
                                    }
                                    (None, None) => {
                                        active_wait
                                            && current.latest_checkpoint_id == Some(checkpoint.id)
                                    }
                                    _ => false,
                                };
                            let native_source =
                                checkpoint.checkpoint_kind == native_checkpoints::SOURCE_KIND;
                            if native_source {
                                let candidate = native_checkpoints::candidate(tx, call.id).await?;
                                let source = native_checkpoints::source(
                                    tx,
                                    &candidate,
                                    &reservation,
                                    Some(provider_response_id),
                                )
                                .await?;
                                if source.id != checkpoint.id
                                    || candidate.final_approval_id != Some(approval.id)
                                    || candidate.binding_hash != approval.binding_hash
                                    || candidate.preview_hash != approval.action_preview_hash
                                {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                                native_checkpoints::cohort(
                                    tx,
                                    native_checkpoints::NativeTurn {
                                        run_id: current.id,
                                        attempt_id: checkpoint.attempt_id,
                                        generation: checkpoint.lease_generation,
                                        response_id: provider_response_id,
                                        budget: &reservation,
                                    },
                                    &candidate,
                                    native_checkpoints::PendingPhase::Waiting,
                                    None,
                                )
                                .await?;
                            }
                            let approval_principal_matches = match (
                                principal_reference.as_ref(),
                                principal_fingerprint.as_deref(),
                            ) {
                                (Some(principal_reference), Some(principal_fingerprint)) => {
                                    approval.principal_subject == principal_reference.subject
                                        && approval.principal_reference_fingerprint
                                            == principal_fingerprint
                                }
                                (None, None) => {
                                    deleting_session
                                        && approval.principal_subject == session.owner_subject
                                }
                                _ => false,
                            };
                            if !parked_graph_valid
                                || checkpoint.run_id != current.id
                                // Only a parked wait can be behind its run: its
                                // claims were given back unused.
                                || checkpoint.lease_generation > current.lease_generation
                                || (active_wait
                                    && checkpoint.lease_generation != current.lease_generation)
                                || (!native_source
                                    && checkpoint.checkpoint_kind != "provider_turn_persisted")
                                || checkpoint.assistant_message_id.is_some()
                                || checkpoint.checkpoint_hash != expected_hash
                                || reservation.session_id != session.id
                                || reservation.scope_kind != reconciliation.expected_scope_kind
                                || reservation.scope_id != reconciliation.expected_scope_id
                                || reservation.tenant_id != reconciliation.expected_tenant_id
                                || reservation.principal_kind
                                    != reconciliation.expected_owner_principal_kind
                                || reservation.principal_subject
                                    != reconciliation.expected_owner_subject
                                || reservation.run_id != current.id
                                || reservation.attempt_id != checkpoint.attempt_id
                                || reservation.lease_generation != checkpoint.lease_generation
                                || reservation.state != "committed"
                                || reservation.actual_runs != Some(1)
                                || reservation.reconciled_at.is_none()
                                || calls.len() >= 4_097
                                || (!native_source
                                    && (relevant.len() != 1 || relevant[0].id != call.id))
                                || call.run_id != current.id
                                || call.lease_generation != checkpoint.lease_generation
                                || call.provider_kind.as_deref()
                                    != Some(reservation.provider_kind.as_str())
                                || call.provider_model.as_deref()
                                    != Some(reservation.provider_model.as_str())
                                || call.provider_response_id.as_deref()
                                    != Some(provider_response_id)
                                || call.budget_reservation_id != Some(budget_reservation_id)
                                || (!native_source && call.tool_call_index != 0)
                                || call.state != ToolCallState::WaitingApproval.as_str()
                                || call.completed_at.is_some()
                                || call.protected_result.is_some()
                                || call.approval_id != Some(approval.id)
                                || call.risk == "read_only"
                                || step.id != call.id
                                || step.run_id != current.id
                                || step.lease_generation != checkpoint.lease_generation
                                || step.step_kind != "application_tool"
                                || step.state != "running"
                                || step.finished_at.is_some()
                                || approval.tool_call_id != call.id
                                || approval.session_id != session.id
                                || !approval_principal_matches
                                || approval.argument_hash != call.argument_hash
                                || approval.tool_fingerprint != call.tool_fingerprint
                                || approval.maximum_uses != 1
                                || approval.consumed_uses != 0
                                || approval.consumed_at.is_some()
                                || !(approval_state_is_terminal || approval_state_expires)
                                || !matches!(
                                    call_state.as_str(),
                                    "approval_denied" | "approval_revoked" | "approval_expired"
                                )
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            if let Some(next_state) = next_approval_state {
                                let approval_update = tx
                                    .compare_and_swap::<AiApprovalRecord>(
                                        &approval.id,
                                        approval.row_version,
                                        AiApprovalRecordWhereInput::default(),
                                        UpdateAiApprovalRecordInput {
                                            state: Some(next_state),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if !matches!(approval_update, ConditionalUpdateOutcome::Updated(_))
                                {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                            let call_update = tx
                                .compare_and_swap::<AiToolCallRecord>(
                                    &call.id,
                                    call.row_version,
                                    AiToolCallRecordWhereInput::default(),
                                    UpdateAiToolCallRecordInput {
                                        state: Some(call_state.clone()),
                                        completed_at: Some(Some(now.unix_timestamp())),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            let step_update = tx
                                .compare_and_swap::<AiRunStepRecord>(
                                    &step.id,
                                    step.row_version,
                                    AiRunStepRecordWhereInput::default(),
                                    UpdateAiRunStepRecordInput {
                                        state: Some(call_state),
                                        finished_at: Some(Some(now.unix_timestamp())),
                                        error_code: Some(Some(reconciliation.outcome_code.clone())),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(step_update, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            (
                                AiRunState::Cancelled,
                                Some(approval.id),
                                Some(call.id),
                                Some(provider_response_id.to_owned()),
                                "cancelled",
                            )
                        }
                        PreparedApprovalWaitOutcome::RecoveryRequired {
                            approval_id,
                            tool_call_id,
                        } => {
                            // Every open approval of the run closes in the terminal
                            // event below, including any this reconciliation could not
                            // identify.
                            (
                                AiRunState::RecoveryRequired,
                                approval_id,
                                tool_call_id,
                                None,
                                "recovery_required",
                            )
                        }
                    };

                    let reconciled_event = match reconciliation.protected_event {
                        Some(protected_event) => {
                            let event_sequence = session
                                .stream_head
                                .checked_add(1)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let session_update = tx
                                .compare_and_swap::<AiSessionRecord>(
                                    &session.id,
                                    session.row_version,
                                    AiSessionRecordWhereInput::default(),
                                    UpdateAiSessionRecordInput {
                                        stream_head: Some(event_sequence),
                                        last_activity_at: Some(now.unix_timestamp()),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            Some((event_sequence, protected_event))
                        }
                        None => None,
                    };
                    let run_update = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(AiRunState::WaitingApproval.as_str()),
                            UpdateAiRunRecordInput {
                                recovery_examined_at: (current.recovery_examined_at != 0)
                                    .then_some(0),
                                state: Some(final_state.as_str().to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                lease_heartbeat_at: Some(None),
                                next_attempt_at: Some(None),
                                error_code: Some(Some(reconciliation.outcome_code.clone())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(run_update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    if let Some((event_sequence, protected_event)) = &reconciled_event {
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: reconciliation.event_id,
                            session_id: session.id,
                            sequence: *event_sequence,
                            event_type: "approval_wait_reconciled".to_owned(),
                            run_id: Some(current.id),
                            causation_id: tool_call_id.or(approval_id).map(|id| id.to_string()),
                            correlation_id: approval_id.unwrap_or(current.id).to_string(),
                            protected_payload: protected_event.clone(),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "ai_worker".to_owned(),
                        actor_subject: reconciliation.worker_id,
                        action: "ai.run.approval_wait_reconcile".to_owned(),
                        resource_kind: "ai_run".to_owned(),
                        resource_reference: current.id.to_string(),
                        outcome: audit_outcome.to_owned(),
                        reason_code: terminal_outcome_code.clone(),
                        correlation_id: approval_id.unwrap_or(current.id).to_string(),
                        causation_id: tool_call_id.map(|id| id.to_string()),
                        policy_version: reconciliation.policy_version,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    if let Some((attempt_id, worker_id)) = active_attempt {
                        tx.insert::<AiRunAttemptOutcomeRecord>(
                            CreateAiRunAttemptOutcomeRecordInput {
                                attempt_id,
                                run_id: current.id,
                                lease_generation: current.lease_generation,
                                worker_id,
                                final_state: final_state.as_str().to_owned(),
                                outcome_code: terminal_outcome_code.clone(),
                                provider_response_id,
                                finished_at: now.unix_timestamp(),
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    append_terminal_run_event_with_filtering(
                        tx,
                        &current,
                        final_state,
                        Some(terminal_outcome_code.as_str()),
                        now,
                        reconciliation.missing_row_is_defect,
                    )
                    .await?;
                    if let Some((event_sequence, _)) = reconciled_event {
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                    }
                    Ok(())
                })
            })
            .await
    }
}
