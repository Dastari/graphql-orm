//! Classification of one expired lease from durable evidence.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use super::filtering::{missing_linked_row, recovery_state_invalid};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::{persisted_state, valid_provider_reference};
use crate::orm_runs::{
    AiRunLease, AiRunServiceLimits, coordinator_checkpoint_hash, final_output_checkpoint_hash,
    native_checkpoints,
};
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiMessageBlockRecord,
    AiMessageBlockRecordWhereInput, AiMessageRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunStepRecord,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaiterRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};
use crate::run_state::CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE;
use crate::{AiOrmBackend, AiRunState};

/// The checkpoint that links the outcome of a durable subscription wait to its
/// queued run.
const WAIT_OUTCOME_KIND: &str = "subscription_wait_adopted";

/// The checkpoint that holds the stored result of one automatic mutation.
const AUTOMATIC_MUTATION_KIND: &str = "automatic_mutation_batch_persisted";

/// Exact transition chosen for one expired active lease.
pub(super) struct ExpiredLeaseTransition {
    pub(super) next_state: AiRunState,
    pub(super) outcome_code: &'static str,
    pub(super) next_retry_count: i64,
    pub(super) next_attempt_at: Option<i64>,
    pub(super) provider_response_id: Option<String>,
}

/// Classifies one expired lease from committed rows only. Every write happens
/// in [`super::lease_recovery::recover_expired_run`]; malformed linked state returns `InternalError`.
pub(super) async fn classify_expired_lease(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: &AiRunLease,
    now: OffsetDateTime,
    limits: AiRunServiceLimits,
    filtering_excluded: bool,
) -> Result<ExpiredLeaseTransition, OrmPublicError> {
    // A missing linked row, or a check that needs a complete set of rows, is
    // proof of a stored defect only when no read can have been filtered
    // (see [`recovery_filtering_excluded`]). Field-to-field contradictions
    // between rows that were read are durable regardless.
    let current_state = persisted_state(current)?;
    let (final_checkpoint, adoptable_tool_batch, inherited_checkpoint) =
        if let Some(checkpoint_id) = current.latest_checkpoint_id {
            let checkpoint = tx
                .query::<AiRunCheckpointRecord>()
                .filter(AiRunCheckpointRecordWhereInput {
                    id: Some(UuidFilter {
                        eq: Some(checkpoint_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(1)
                .fetch_one()
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(|| missing_linked_row(filtering_excluded))?;
            // A checkpoint written by an earlier attempt is inherited only by an
            // adoption requeue: `claim_once` keeps the pointer for the adopting
            // attempt, which clears it when it consumes the batch. Validate it
            // against the attempt and generation that wrote it.
            let source_attempt_id = checkpoint.attempt_id;
            let source_generation = checkpoint.lease_generation;
            let inherited = source_generation < lease.lease_generation;
            if checkpoint.run_id != current.id
                || source_generation > lease.lease_generation
                || (!inherited && source_attempt_id != lease.attempt_id)
                || (inherited
                    && !matches!(
                        checkpoint.checkpoint_kind.as_str(),
                        "tool_batch_persisted"
                            | "supervised_tool_batch_persisted"
                            | AUTOMATIC_MUTATION_KIND
                            | WAIT_OUTCOME_KIND
                            | native_checkpoints::OUTCOME_KIND
                    ))
            {
                return Err(recovery_state_invalid());
            }
            if checkpoint.checkpoint_kind == "assistant_output_persisted" {
                let message_id = checkpoint
                    .assistant_message_id
                    .ok_or_else(recovery_state_invalid)?;
                let budget_reservation_id = checkpoint
                    .budget_reservation_id
                    .ok_or_else(recovery_state_invalid)?;
                let reservation = tx
                    .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                if reservation.session_id != current.session_id
                    || reservation.run_id != current.id
                    || reservation.attempt_id != source_attempt_id
                    || reservation.lease_generation != source_generation
                    || reservation.state != "committed"
                    || reservation.actual_runs != Some(1)
                    || reservation.reconciled_at.is_none()
                {
                    return Err(recovery_state_invalid());
                }
                let expected_hash = final_output_checkpoint_hash(
                    lease.run_id,
                    source_attempt_id,
                    source_generation,
                    message_id,
                    checkpoint.provider_response_id.as_deref(),
                    budget_reservation_id,
                );
                if checkpoint.checkpoint_hash != expected_hash {
                    return Err(recovery_state_invalid());
                }
                let message = tx
                    .find_by_id::<AiMessageRecord>(&message_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                if message.session_id != current.session_id
                    || message.run_id != Some(current.id)
                    || message.message_role != "assistant"
                    || message.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                    || message.provider_model.as_deref()
                        != Some(reservation.provider_model.as_str())
                    || message.completion_state != "complete"
                    || message.finalized_at.is_none()
                    || !(1..=4_096).contains(&message.block_count)
                {
                    return Err(recovery_state_invalid());
                }
                let mut blocks = tx
                    .query::<AiMessageBlockRecord>()
                    .filter(AiMessageBlockRecordWhereInput {
                        message_id: Some(UuidFilter {
                            eq: Some(message_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(message.block_count + 1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                blocks.sort_by_key(|block| block.block_index);
                // Completeness: the count and the index sequence are derived
                // from enumerating the visible blocks.
                if i64::try_from(blocks.len()).ok() != Some(message.block_count)
                    || blocks
                        .iter()
                        .enumerate()
                        .any(|(index, block)| i64::try_from(index).ok() != Some(block.block_index))
                {
                    return Err(missing_linked_row(filtering_excluded));
                }
                if blocks
                    .iter()
                    .any(|block| block.byte_count < 0 || block.line_count < 1)
                {
                    return Err(recovery_state_invalid());
                }
                (Some(checkpoint.provider_response_id), false, inherited)
            } else if matches!(
                checkpoint.checkpoint_kind.as_str(),
                "tool_batch_persisted"
                    | "supervised_tool_batch_persisted"
                    | AUTOMATIC_MUTATION_KIND
                    | native_checkpoints::OUTCOME_KIND
            ) {
                let native_outcome = checkpoint.checkpoint_kind == native_checkpoints::OUTCOME_KIND;
                let supervised = native_outcome
                    || checkpoint.checkpoint_kind == "supervised_tool_batch_persisted";
                let automatic = checkpoint.checkpoint_kind == AUTOMATIC_MUTATION_KIND;
                let provider_response_id = checkpoint.provider_response_id.as_deref();
                if provider_response_id.is_some_and(|value| !valid_provider_reference(value)) {
                    return Err(recovery_state_invalid());
                }
                let budget_reservation_id = checkpoint
                    .budget_reservation_id
                    .ok_or_else(recovery_state_invalid)?;
                let protected_state = checkpoint
                    .protected_state
                    .as_ref()
                    .filter(|state| {
                        serde_json::to_vec(state)
                            .is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
                    })
                    .ok_or_else(recovery_state_invalid)?;
                if checkpoint.assistant_message_id.is_some() {
                    return Err(recovery_state_invalid());
                }
                let reservation = tx
                    .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                // The approved mutation of an ordinary turn that parked its
                // provider session ran under the later generation that claimed
                // the approval, with the reservation of the parking attempt.
                let parked_source = checkpoint.checkpoint_kind == "supervised_tool_batch_persisted"
                    && reservation.lease_generation < source_generation
                    && crate::orm_runs::reservation_parked_for_approval(
                        tx,
                        current.id,
                        &reservation,
                        checkpoint.provider_response_id.as_deref(),
                    )
                    .await?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                if reservation.session_id != current.session_id
                    || reservation.run_id != current.id
                    || (!native_outcome
                        && !parked_source
                        && (reservation.attempt_id != source_attempt_id
                            || reservation.lease_generation != source_generation))
                    || reservation.state != "committed"
                    || reservation.actual_runs != Some(1)
                    || reservation.reconciled_at.is_none()
                    || reservation.provider_kind.trim().is_empty()
                    || reservation.provider_model.trim().is_empty()
                {
                    return Err(recovery_state_invalid());
                }
                let expected_hash = coordinator_checkpoint_hash(
                    lease.run_id,
                    source_attempt_id,
                    source_generation,
                    checkpoint.id,
                    &checkpoint.checkpoint_kind,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                    provider_response_id,
                    budget_reservation_id,
                    protected_state,
                )
                .map_err(|_| recovery_state_invalid())?;
                if checkpoint.checkpoint_hash != expected_hash {
                    return Err(recovery_state_invalid());
                }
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
                    .filter(|call| {
                        call.lease_generation == source_generation
                            && call.provider_response_id.as_deref() == provider_response_id
                            && call.budget_reservation_id == Some(budget_reservation_id)
                    })
                    .collect::<Vec<_>>();
                // Completeness: counts derived from enumerating the batch.
                if relevant.is_empty()
                    || relevant.len() > 4_096
                    || ((supervised || automatic) && relevant.len() != 1)
                {
                    return Err(missing_linked_row(filtering_excluded));
                }
                if relevant.iter().any(|call| {
                    !matches!(call.state.as_str(), "completed" | "execution_failed")
                        || call.protected_result.is_none()
                        || call.result_egress_decision_id.is_none()
                        || call.result_egress_manifest_hash.is_none()
                        || call.completed_at.is_none()
                }) {
                    return Err(recovery_state_invalid());
                }
                if native_outcome {
                    native_checkpoints::outcome(
                        tx,
                        current.id,
                        current.session_id,
                        source_generation,
                        &reservation,
                        provider_response_id,
                        relevant[0].id,
                        None,
                        None,
                    )
                    .await
                    .map_err(|error| match error {
                        native_checkpoints::NativeCheckError::Contradiction => {
                            recovery_state_invalid()
                        }
                        native_checkpoints::NativeCheckError::Incomplete
                        | native_checkpoints::NativeCheckError::Missing => {
                            missing_linked_row(filtering_excluded)
                        }
                        native_checkpoints::NativeCheckError::Operational(error) => error,
                    })?;
                }
                for call in relevant {
                    let authorization_matches = if supervised {
                        let Some(approval_id) = call.approval_id else {
                            return Err(recovery_state_invalid());
                        };
                        let approval = tx
                            .find_by_id::<AiApprovalRecord>(&approval_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                        matches!(
                            call.risk.as_str(),
                            "low_risk_write" | "non_idempotent_write" | "high_impact"
                        ) && approval.tool_call_id == call.id
                            && approval.session_id == current.session_id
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
                    } else if automatic {
                        // The mutation ran. Its stored result continues the
                        // run, so it never runs again.
                        matches!(
                            call.risk.as_str(),
                            "low_risk_write" | "non_idempotent_write"
                        ) && call.approval_id.is_none()
                    } else {
                        call.risk == "read_only" && call.approval_id.is_none()
                    };
                    let step = tx
                        .find_by_id::<AiRunStepRecord>(&call.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                    if step.run_id != current.id
                        || step.lease_generation != source_generation
                        || step.state != call.state
                        || step.finished_at.is_none()
                        || !authorization_matches
                    {
                        return Err(recovery_state_invalid());
                    }
                }
                // Read-only provider-retained/stateless batches
                // and the narrow supervised and automatic
                // provider-retained batches have complete durable
                // tool/approval/step/budget proof here. The
                // adopter still opens and validates every
                // protected row under current authority before
                // transport.
                (None, true, inherited)
            } else if checkpoint.checkpoint_kind == WAIT_OUTCOME_KIND {
                crate::orm_support::heap_future(|| {
                    validate_wait_outcome(tx, current, lease, &checkpoint, filtering_excluded)
                })
                .await?;
                (None, true, inherited)
            } else {
                (None, false, inherited)
            }
        } else {
            (None, false, false)
        };
    if (final_checkpoint.is_some() && current_state != AiRunState::Running)
        || (adoptable_tool_batch
            && current_state != AiRunState::Running
            && !(inherited_checkpoint && current_state == AiRunState::Leased))
    {
        return Err(recovery_state_invalid());
    }
    let (next_state, outcome_code, next_retry_count, next_attempt_at, provider_response_id) =
        if let Some(provider_response_id) = final_checkpoint {
            (
                AiRunState::Completed,
                "lease_expired_after_output_persisted",
                current.retry_count,
                None,
                provider_response_id,
            )
        } else if adoptable_tool_batch {
            let retry_count =
                u32::try_from(current.retry_count).map_err(|_| recovery_state_invalid())?;
            if retry_count >= limits.maximum_run_retries {
                (
                    AiRunState::RecoveryRequired,
                    CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE,
                    current.retry_count,
                    None,
                    None,
                )
            } else {
                (
                    AiRunState::RetryScheduled,
                    "checkpoint_adoption_ready",
                    current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(recovery_state_invalid)?,
                    Some(now.unix_timestamp()),
                    None,
                )
            }
        } else if current_state == AiRunState::Leased {
            let retry_count =
                u32::try_from(current.retry_count).map_err(|_| recovery_state_invalid())?;
            if retry_count >= limits.maximum_run_retries {
                (
                    AiRunState::Failed,
                    "lease_expired_retry_exhausted",
                    current.retry_count,
                    None,
                    None,
                )
            } else {
                (
                    AiRunState::RetryScheduled,
                    "lease_expired_before_start",
                    current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(recovery_state_invalid)?,
                    Some(now.unix_timestamp()),
                    None,
                )
            }
        } else {
            (
                AiRunState::RecoveryRequired,
                "lease_expired_after_start",
                current.retry_count,
                None,
                None,
            )
        };
    Ok(ExpiredLeaseTransition {
        next_state,
        outcome_code,
        next_retry_count,
        next_attempt_at,
        provider_response_id,
    })
}

/// Proves that the outcome of a subscription wait was queued for `current` and
/// not consumed yet, so that another attempt can adopt it.
///
/// The wait service wrote `checkpoint` for the attempt that registered the
/// wait, and the pointer is cleared in the transaction that consumes the
/// outcome. The waiting call is a read, so nothing can repeat. The adopting
/// attempt still opens and authorizes every protected row itself.
async fn validate_wait_outcome(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: &AiRunLease,
    checkpoint: &AiRunCheckpointRecord,
    filtering_excluded: bool,
) -> Result<(), OrmPublicError> {
    let budget_reservation_id = checkpoint
        .budget_reservation_id
        .ok_or_else(recovery_state_invalid)?;
    let protected_state = checkpoint
        .protected_state
        .as_ref()
        .ok_or_else(recovery_state_invalid)?;
    if checkpoint.lease_generation >= lease.lease_generation
        || checkpoint.assistant_message_id.is_some()
        || checkpoint.provider_response_id.is_some()
    {
        return Err(recovery_state_invalid());
    }
    let reservation = tx
        .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
    if reservation.session_id != current.session_id
        || reservation.run_id != current.id
        || reservation.attempt_id != checkpoint.attempt_id
        || reservation.lease_generation != checkpoint.lease_generation
        || reservation.state != "committed"
    {
        return Err(recovery_state_invalid());
    }
    let expected_hash = coordinator_checkpoint_hash(
        lease.run_id,
        checkpoint.attempt_id,
        checkpoint.lease_generation,
        checkpoint.id,
        WAIT_OUTCOME_KIND,
        &reservation.provider_kind,
        &reservation.provider_model,
        None,
        budget_reservation_id,
        protected_state,
    )
    .map_err(|_| recovery_state_invalid())?;
    let adoption = tx
        .find_by_id::<AiSubscriptionWaitAdoptionRecord>(&checkpoint.id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
    let claim_is_valid = match (
        adoption.state.as_str(),
        adoption.claimed_attempt_id,
        adoption.claimed_lease_generation,
    ) {
        ("queued", None, None) => true,
        ("claimed", Some(_), Some(generation)) => generation <= lease.lease_generation,
        _ => false,
    };
    if checkpoint.checkpoint_hash != expected_hash
        || adoption.checkpoint_fingerprint != expected_hash
        || adoption.run_id != current.id
        || adoption.consumed_at.is_some()
        || !claim_is_valid
    {
        return Err(recovery_state_invalid());
    }
    let waiter = tx
        .find_by_id::<AiSubscriptionWaiterRecord>(&adoption.waiter_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
    let call = tx
        .find_by_id::<AiToolCallRecord>(&adoption.tool_call_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
    let step = tx
        .find_by_id::<AiRunStepRecord>(&adoption.tool_call_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
    if waiter.run_id != current.id
        || waiter.session_id != current.session_id
        || waiter.tool_call_id != call.id
        || waiter.state != "adopted"
        || waiter.source_attempt_id != checkpoint.attempt_id
        || waiter.source_lease_generation != checkpoint.lease_generation
        || call.run_id != current.id
        || call.risk != "read_only"
        || call.state != "waiting_subscription"
        || call.completed_at.is_some()
        || call.budget_reservation_id != Some(budget_reservation_id)
        || step.run_id != current.id
        || step.state != "waiting_subscription"
    {
        return Err(recovery_state_invalid());
    }
    Ok(())
}
