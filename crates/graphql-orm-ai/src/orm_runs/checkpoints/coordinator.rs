//! Protected coordinator checkpoint persistence.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, PreparedCoordinatorCheckpoint, PreparedNativeCheckpointBinding,
    canonical_second, coordinator_checkpoint_hash, exact_state, lease_from_record,
    load_and_validate_active_lease, native_checkpoints, retry_transaction,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunStepRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiRunCheckpointRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    pub(crate) async fn append_coordinator_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint: PreparedCoordinatorCheckpoint,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let checkpoint = checkpoint.clone();
            let lease = lease.clone();
 self.database.transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    let valid_kind = match checkpoint.checkpoint_kind.as_str() {
                        "provider_turn_persisted" => checkpoint.completed_tools.is_empty(),
                        native_checkpoints::COMPLETED_KIND => {
                            !checkpoint.completed_tools.is_empty()
                                && matches!(
                                    checkpoint.native_binding,
                                    Some(PreparedNativeCheckpointBinding::Completed { .. })
                                )
                        }
                        "tool_batch_persisted" => !checkpoint.completed_tools.is_empty(),
                        "supervised_tool_batch_persisted"
                        | "automatic_mutation_batch_persisted" => {
                            checkpoint.completed_tools.len() == 1
                        }
                        native_checkpoints::SOURCE_KIND => matches!(
                            checkpoint.native_binding,
                            Some(PreparedNativeCheckpointBinding::Source { .. })
                        ),
                        native_checkpoints::OUTCOME_KIND => {
                            checkpoint.completed_tools.len() == 1
                                && matches!(
                                    checkpoint.native_binding,
                                    Some(PreparedNativeCheckpointBinding::Outcome { .. })
                                )
                        }
                        _ => false,
                    };
                    if (checkpoint.native_binding.is_some()
                        && !matches!(
                            checkpoint.checkpoint_kind.as_str(),
                            native_checkpoints::SOURCE_KIND
                                | native_checkpoints::OUTCOME_KIND
                                | native_checkpoints::COMPLETED_KIND
                        ))
                        || persisted_state(&current)? != AiRunState::Running
                        || !valid_kind
                        || checkpoint.provider_kind.trim().is_empty()
                        || checkpoint.provider_model.trim().is_empty()
                        || checkpoint.checkpoint_hash.len() != 64
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let reservation = tx
                        .find_by_id::<AiBudgetReservationRecord>(&checkpoint.budget_reservation_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let native_outcome =
                        checkpoint.checkpoint_kind == native_checkpoints::OUTCOME_KIND;
                    if let Some(binding) = &checkpoint.native_binding {
                        let expected_ids = checkpoint
                            .completed_tools
                            .iter()
                            .map(|tool| tool.id)
                            .collect::<BTreeSet<_>>();
                        if expected_ids.len() != checkpoint.completed_tools.len()
                            || coordinator_checkpoint_hash(
                                lease.run_id,
                                lease.attempt_id,
                                lease.lease_generation,
                                checkpoint.id,
                                &checkpoint.checkpoint_kind,
                                &checkpoint.provider_kind,
                                &checkpoint.provider_model,
                                checkpoint.provider_response_id.as_deref(),
                                checkpoint.budget_reservation_id,
                                &checkpoint.protected_state,
                            )
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?
                                != checkpoint.checkpoint_hash
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        match binding {
                            PreparedNativeCheckpointBinding::Completed { tool_versions } => {
                                if tool_versions.len() != checkpoint.completed_tools.len()
                                    || tool_versions
                                        .iter()
                                        .map(|(id, _, _)| *id)
                                        .collect::<BTreeSet<_>>()
                                        != expected_ids
                                {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                                for (index, ((id, call_version, step_version), expected)) in
                                    tool_versions
                                        .iter()
                                        .zip(&checkpoint.completed_tools)
                                        .enumerate()
                                {
                                    let call = tx
                                        .find_by_id::<AiToolCallRecord>(id)
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(OrmPublicError::not_found)?;
                                    let step = tx
                                        .find_by_id::<AiRunStepRecord>(id)
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(OrmPublicError::not_found)?;
                                    if *id != expected.id
                                        || call.row_version != *call_version
                                        || step.row_version != *step_version
                                        || call.tool_call_index
                                            != i64::try_from(index).map_err(|_| {
                                                OrmPublicError::new(OrmErrorCode::Conflict)
                                            })?
                                    {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                }
                            }
                            PreparedNativeCheckpointBinding::Source {
                                candidate_id,
                                pending_call_index,
                                callback_count,
                            } => {
                                let candidate =
                                    native_checkpoints::candidate(tx, *candidate_id).await?;
                                let ordinary = native_checkpoints::cohort(
                                    tx,
                                    native_checkpoints::NativeTurn {
                                        run_id: lease.run_id.0,
                                        attempt_id: lease.attempt_id,
                                        generation: lease.lease_generation,
                                        response_id: checkpoint
                                            .provider_response_id
                                            .as_deref()
                                            .ok_or_else(|| {
                                                OrmPublicError::new(OrmErrorCode::Conflict)
                                            })?,
                                        budget: &reservation,
                                    },
                                    &candidate,
                                    native_checkpoints::PendingPhase::Prepared,
                                    Some((*pending_call_index, *callback_count)),
                                )
                                .await?;
                                if ordinary != expected_ids {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                            PreparedNativeCheckpointBinding::Outcome {
                                candidate_id,
                                source_checkpoint_id,
                                pending_call_index,
                                callback_count,
                            } => {
                                if expected_ids != BTreeSet::from([*candidate_id]) {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                                native_checkpoints::outcome(
                                    tx,
                                    lease.run_id.0,
                                    lease.session_id.0,
                                    lease.lease_generation,
                                    &reservation,
                                    checkpoint.provider_response_id.as_deref(),
                                    *candidate_id,
                                    Some(*source_checkpoint_id),
                                    Some((*pending_call_index, *callback_count)),
                                )
                                .await?;
                            }
                        }
                    }
                    // The approved mutation of an ordinary turn that parked
                    // its provider session runs under the later generation
                    // that claimed the approval, while the provider turn and
                    // its reservation belong to the attempt that parked. That
                    // parked checkpoint is still the run's latest one here.
                    let parked_source = checkpoint.checkpoint_kind
                        == "supervised_tool_batch_persisted"
                        && reservation.lease_generation < lease.lease_generation
                        && match current.latest_checkpoint_id {
                            Some(parked_id) => tx
                                .query::<AiRunCheckpointRecord>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    id: Some(UuidFilter {
                                        eq: Some(parked_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_one()
                                .await
                                .map_err(OrmPublicError::from)?
                                .is_some_and(|parked| {
                                    parked.run_id == lease.run_id.0
                                        && parked.checkpoint_kind == "approval_wait_parked"
                                        && parked.attempt_id == reservation.attempt_id
                                        && parked.lease_generation
                                            == reservation.lease_generation
                                        && parked.budget_reservation_id
                                            == Some(reservation.id)
                                        && parked.provider_response_id
                                            == checkpoint.provider_response_id
                                }),
                            None => false,
                        }
                        && crate::orm_runs::reservation_parked_for_approval(
                            tx,
                            lease.run_id.0,
                            &reservation,
                            checkpoint.provider_response_id.as_deref(),
                        )
                        .await?
                            == Some(true);
                    if reservation.session_id != lease.session_id.0
                        || reservation.run_id != lease.run_id.0
                        || (!native_outcome
                            && !parked_source
                            && (reservation.attempt_id != lease.attempt_id
                                || reservation.lease_generation != lease.lease_generation))
                        || reservation.provider_kind != checkpoint.provider_kind
                        || reservation.provider_model != checkpoint.provider_model
                        || reservation.state != "committed"
                        || reservation.actual_runs != Some(1)
                        || reservation.reconciled_at.is_none()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    for expected in &checkpoint.completed_tools {
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&expected.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&expected.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let authorization_matches = match checkpoint.checkpoint_kind.as_str() {
                            "tool_batch_persisted" => {
                                call.risk == "read_only" && call.approval_id.is_none()
                            }
                            // The one automatic mutation of the turn ran
                            // without an approval, so none may be linked.
                            "automatic_mutation_batch_persisted" => {
                                matches!(
                                    call.risk.as_str(),
                                    "low_risk_write" | "non_idempotent_write"
                                ) && call.approval_id.is_none()
                            }
                            native_checkpoints::COMPLETED_KIND => {
                                matches!(
                                    call.risk.as_str(),
                                    "read_only" | "low_risk_write" | "non_idempotent_write"
                                ) && call.approval_id.is_none()
                                    && (call.state != "execution_failed"
                                        || call.risk == "read_only"
                                        || crate::orm_tools::native_preflight_failure_code(&call).is_some()
                                        || (call.authorization_code.as_deref().and_then(crate::ToolPreExecutionRejectionReason::from_failure_code).is_some()
                                            && call.result_classification.as_deref() == Some("public")))
                            }
                            native_checkpoints::SOURCE_KIND => {
                                matches!(
                                    call.risk.as_str(),
                                    "read_only" | "low_risk_write" | "non_idempotent_write"
                                ) && call.approval_id.is_none()
                            }
                            "supervised_tool_batch_persisted"
                            | native_checkpoints::OUTCOME_KIND => {
                                let Some(approval_id) = call.approval_id else {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                };
                                let approval = tx
                                    .find_by_id::<AiApprovalRecord>(&approval_id)
                                    .await
                                    .map_err(OrmPublicError::from)?
                                    .ok_or_else(OrmPublicError::not_found)?;
                                matches!(
                                    call.risk.as_str(),
                                    "low_risk_write" | "non_idempotent_write" | "high_impact"
                                ) && approval.tool_call_id == call.id
                                    && approval.session_id == lease.session_id.0
                                    && approval.state == "consumed"
                                    && approval.maximum_uses == 1
                                    && approval.consumed_uses == 1
                                    && approval.consumed_at.is_some()
                                    && approval.argument_hash == call.argument_hash
                                    && approval.tool_fingerprint == call.tool_fingerprint
                                    && call.authorization_policy_version.as_deref()
                                        == Some(approval.policy_version.as_str())
                                    && call.authorization_state_digest.as_deref()
                                        == Some(approval.authorization_state_digest.as_str())
                            }
                            _ => false,
                        };
                        if call.run_id != lease.run_id.0
                            || call.lease_generation != lease.lease_generation
                            || call.provider_call_id != expected.provider_call_id
                            || call.provider_facing_tool_id() != expected.tool_id
                            || call.provider_kind.as_deref()
                                != Some(checkpoint.provider_kind.as_str())
                            || call.provider_model.as_deref()
                                != Some(checkpoint.provider_model.as_str())
                            || call.provider_response_id != checkpoint.provider_response_id
                            || call.budget_reservation_id != Some(checkpoint.budget_reservation_id)
                            || !matches!(call.state.as_str(), "completed" | "execution_failed")
                            || call.protected_result.is_none()
                            || call.result_egress_decision_id.is_none()
                            || call.result_egress_manifest_hash.as_deref()
                                != Some(expected.result_egress_manifest_hash.as_str())
                            || call.completed_at.is_none()
                            || step.run_id != lease.run_id.0
                            || step.lease_generation != lease.lease_generation
                            || step.state != call.state
                            || step.finished_at.is_none()
                            || !authorization_matches
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    }
                    if matches!(
                        checkpoint.checkpoint_kind.as_str(),
                        "tool_batch_persisted"
                            | "supervised_tool_batch_persisted"
                            | "automatic_mutation_batch_persisted"
                            | native_checkpoints::COMPLETED_KIND
                    ) {
                        let expected_ids = checkpoint
                            .completed_tools
                            .iter()
                            .map(|tool| tool.id)
                            .collect::<BTreeSet<_>>();
                        let calls = tx
                            .query::<AiToolCallRecord>()
                            .filter(AiToolCallRecordWhereInput {
                                run_id: Some(UuidFilter {
                                    eq: Some(lease.run_id.0),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(4_097)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if checkpoint.checkpoint_kind == native_checkpoints::COMPLETED_KIND
                            && calls.len() >= 4_097
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let actual_ids = calls
                            .iter()
                            .filter(|call| {
                                if checkpoint.checkpoint_kind == native_checkpoints::COMPLETED_KIND
                                {
                                    return call.budget_reservation_id
                                        == Some(checkpoint.budget_reservation_id);
                                }
                                call.lease_generation == lease.lease_generation
                                    && call.provider_response_id.as_deref()
                                        == checkpoint.provider_response_id.as_deref()
                                    && call.budget_reservation_id
                                        == Some(checkpoint.budget_reservation_id)
                            })
                            .map(|call| call.id)
                            .collect::<BTreeSet<_>>();
                        if actual_ids != expected_ids {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    }
                    let expiry = now
                        .checked_add(lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let run_update = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(AiRunState::Running.as_str()),
                            UpdateAiRunRecordInput {
                                lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                latest_checkpoint_id: Some(Some(checkpoint.id)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated_run = match run_update {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    if let (Some(profile), Some(response_id)) = (
                        checkpoint.retained_response_profile.as_deref(),
                        checkpoint.provider_response_id.as_deref(),
                    ) {
                        crate::orm_session_retention::record_retained_provider_response(
                            tx,
                            lease.session_id.0,
                            &checkpoint.provider_kind,
                            profile,
                            response_id,
                            now.unix_timestamp(),
                        )
                        .await?;
                    }
                    tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                        id: checkpoint.id,
                        run_id: lease.run_id.0,
                        attempt_id: lease.attempt_id,
                        lease_generation: lease.lease_generation,
                        checkpoint_kind: checkpoint.checkpoint_kind,
                        provider_response_id: checkpoint.provider_response_id,
                        budget_reservation_id: Some(checkpoint.budget_reservation_id),
                        assistant_message_id: None,
                        protected_state: Some(checkpoint.protected_state),
                        checkpoint_hash: checkpoint.checkpoint_hash,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    lease_from_record(&updated_run)
                })
            })
})
.await
            .map_err(map_transaction)
    }
}
