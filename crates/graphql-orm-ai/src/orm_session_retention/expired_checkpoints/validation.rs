use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::native_checkpoints;
use super::super::support::{
    BoundedRetentionRows, PROTECTED_RUN_CHECKPOINT_KINDS, bounded_retention_rows,
    bounded_retention_rows_for_ids,
};
use super::super::validation::{stamped_by_end_of_attempt, validate_tool_call};
use super::context::{ExpiredCheckpointLimits, ExpiredCheckpointTarget};
use super::final_output::validate_final_output_proof;
use super::selection::SelectedExpiredCheckpoints;
use super::tool_graph::validate_tool_call_graph;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiBudgetReservationRecord,
    AiBudgetReservationRecordWhereInput, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunAttemptRecord, AiRunAttemptRecordWhereInput,
    AiRunCheckpointRetentionProjection, AiRunRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

/// The outcome of a subscription, written for the attempt that waited for it.
const SUBSCRIPTION_WAIT_ADOPTED: &str = "subscription_wait_adopted";

pub(super) struct ValidatedBudget {
    pub(super) id: Uuid,
    pub(super) record: AiBudgetReservationRecord,
}

pub(super) struct CheckpointToolGraph<'a> {
    pub(super) calls: &'a [AiToolCallRecord],
    pub(super) approvals: &'a [AiApprovalRecord],
    pub(super) calls_by_id: HashMap<Uuid, &'a AiToolCallRecord>,
    pub(super) approvals_by_id: HashMap<Uuid, &'a AiApprovalRecord>,
    /// Whether a row that was not found is proven to be absent.
    filtering_excluded: bool,
}

pub(super) async fn validate_expired_checkpoints(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    target: &ExpiredCheckpointTarget,
    selected: &SelectedExpiredCheckpoints,
    limits: &ExpiredCheckpointLimits,
    filtering_excluded: bool,
) -> Result<bool, OrmPublicError> {
    let eligible_run_ids = selected
        .eligible
        .iter()
        .map(|checkpoint| checkpoint.run_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let maximum_calls = usize::try_from(limits.tool_call_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let calls = bounded_retention_rows_for_ids!(
        maintenance,
        AiToolCallRecord,
        &eligible_run_ids,
        |chunk| AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                in_list: Some(chunk),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_calls,
        limits.retention_query_page_size
    );
    if calls.overflowed {
        return Ok(false);
    }
    let maximum_approvals = usize::try_from(limits.approval_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let approvals = if calls.rows.is_empty() {
        BoundedRetentionRows {
            rows: Vec::new(),
            overflowed: false,
        }
    } else {
        bounded_retention_rows!(
            maintenance,
            AiApprovalRecord,
            AiApprovalRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(target.session_id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            maximum_approvals,
            limits.retention_query_page_size
        )
    };
    if approvals.overflowed {
        return Ok(false);
    }
    let graph = CheckpointToolGraph {
        calls: &calls.rows,
        approvals: &approvals.rows,
        calls_by_id: calls
            .rows
            .iter()
            .map(|call| (call.id, call))
            .collect::<HashMap<_, _>>(),
        approvals_by_id: approvals
            .rows
            .iter()
            .map(|approval| (approval.id, approval))
            .collect::<HashMap<_, _>>(),
        filtering_excluded,
    };
    for call in graph.calls {
        validate_tool_call(call, &eligible_run_ids)?;
    }

    let mut validated_native_groups = HashSet::new();
    for checkpoint in &selected.eligible {
        let Some(run) = selected.terminal_runs.get(&checkpoint.run_id) else {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        };
        if native_checkpoints::is_native(&checkpoint.checkpoint_kind) {
            let group_key = (checkpoint.run_id, checkpoint.budget_reservation_id);
            if validated_native_groups.insert(group_key)
                && !native_checkpoints::validate(
                    maintenance,
                    checkpoint,
                    run,
                    target.session_id,
                    target.raw_cutoff,
                    graph.calls,
                    &graph.approvals_by_id,
                )
                .await?
            {
                return Ok(false);
            }
            continue;
        }
        if !validate_standard_checkpoint(maintenance, target, checkpoint, run, &graph).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn validate_standard_checkpoint(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    target: &ExpiredCheckpointTarget,
    checkpoint: &AiRunCheckpointRetentionProjection,
    run: &AiRunRecord,
    graph: &CheckpointToolGraph<'_>,
) -> Result<bool, OrmPublicError> {
    if checkpoint.id.is_nil()
        || checkpoint.attempt_id.is_nil()
        || checkpoint.lease_generation <= 0
        || checkpoint.lease_generation > run.lease_generation
        || !PROTECTED_RUN_CHECKPOINT_KINDS.contains(&checkpoint.checkpoint_kind.as_str())
        || checkpoint
            .provider_response_id
            .as_ref()
            .is_some_and(|value| {
                value.trim().is_empty()
                    || value.len() > 1_024
                    || value.chars().any(char::is_control)
            })
        || checkpoint.budget_reservation_id.is_none()
        || checkpoint.assistant_message_id.is_some()
        || checkpoint.checkpoint_hash.len() != 64
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let Some(outcome) = validate_attempt_and_outcome(maintenance, checkpoint).await? else {
        return Ok(false);
    };
    let Some(budget) =
        validate_budget_reservation(maintenance, target.session_id, checkpoint).await?
    else {
        return Ok(false);
    };

    // Every turn has its own budget reservation, so the reservation names the
    // calls of the turn. A call that does not fit the turn proves nothing.
    let relevant_calls = graph
        .calls
        .iter()
        .filter(|call| {
            call.run_id == checkpoint.run_id && call.budget_reservation_id == Some(budget.id)
        })
        .collect::<Vec<_>>();
    if !relevant_calls
        .iter()
        .all(|call| call_belongs_to_turn(call, checkpoint, run, &outcome))
    {
        return Ok(false);
    }
    if checkpoint.checkpoint_kind == "provider_turn_persisted"
        && relevant_calls.is_empty()
        && !(graph.filtering_excluded && turn_was_given_up_for_retry(&outcome))
        && !validate_final_output_proof(maintenance, target, run, checkpoint, &outcome, &budget)
            .await?
    {
        return Ok(false);
    }
    validate_tool_call_graph(maintenance, target, checkpoint, &relevant_calls, graph).await
}

/// Whether the call carries the provider response and the generation of the turn
/// that requested it. An approved call that another worker resumed moves on to
/// a later generation: the next one, unless earlier claims were given back. The
/// adopted outcome of a subscription is no provider response, so its checkpoint
/// names none. It exists only for an attempt that ended in that wait.
fn call_belongs_to_turn(
    call: &AiToolCallRecord,
    checkpoint: &AiRunCheckpointRetentionProjection,
    run: &AiRunRecord,
    outcome: &AiRunAttemptOutcomeRecord,
) -> bool {
    let response_fits = call.provider_response_id == checkpoint.provider_response_id
        || (checkpoint.checkpoint_kind == SUBSCRIPTION_WAIT_ADOPTED
            && checkpoint.provider_response_id.is_none()
            && outcome.final_state == AiRunState::WaitingSubscription.as_str());
    response_fits
        && (call.lease_generation == checkpoint.lease_generation
            || (call.approval_id.is_some()
                && outcome.final_state == AiRunState::WaitingApproval.as_str()
                && checkpoint.lease_generation < call.lease_generation
                && call.lease_generation <= run.lease_generation))
}

/// Whether the attempt of a turn without tool calls ended for a retry. No final
/// output of that attempt can exist then, and the run is closed, so nothing can
/// continue from the turn. The caller must know that no call is only hidden.
fn turn_was_given_up_for_retry(outcome: &AiRunAttemptOutcomeRecord) -> bool {
    outcome.final_state == AiRunState::RetryScheduled.as_str()
}

async fn validate_attempt_and_outcome(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    checkpoint: &AiRunCheckpointRetentionProjection,
) -> Result<Option<AiRunAttemptOutcomeRecord>, OrmPublicError> {
    let attempts = maintenance
        .query::<AiRunAttemptRecord>()
        .filter(AiRunAttemptRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(checkpoint.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if attempts.len() != 1 {
        return Ok(None);
    }
    let attempt = &attempts[0];
    if attempt.id != checkpoint.attempt_id
        || attempt.run_id != checkpoint.run_id
        || attempt.lease_generation != checkpoint.lease_generation
        || attempt.worker_id.trim().is_empty()
        || attempt.worker_id.len() > 256
        || attempt.worker_id.chars().any(char::is_control)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    // The database stamps the checkpoint and the service clock stamps the
    // attempt. An order that the two clocks do not prove blocks the purge, but
    // it does not make the rows malformed.
    if attempt.claimed_at > checkpoint.created_at {
        return Ok(None);
    }
    let mut outcomes = maintenance
        .query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            attempt_id: Some(UuidFilter {
                eq: Some(checkpoint.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if outcomes.len() != 1 {
        return Ok(None);
    }
    let outcome = outcomes.remove(0);
    let outcome_state = AiRunState::from_persisted(&outcome.final_state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if outcome.attempt_id != attempt.id
        || outcome.run_id != attempt.run_id
        || outcome.lease_generation != attempt.lease_generation
        || outcome.worker_id != attempt.worker_id
        || outcome.outcome_code.trim().is_empty()
        || outcome.outcome_code.len() > 200
        || outcome.outcome_code.chars().any(char::is_control)
        || outcome.finished_at < attempt.claimed_at
        || !matches!(
            outcome_state,
            AiRunState::Queued
                | AiRunState::RetryScheduled
                | AiRunState::WaitingApproval
                | AiRunState::WaitingSubscription
                | AiRunState::RecoveryRequired
                | AiRunState::Completed
                | AiRunState::Failed
                | AiRunState::Cancelled
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    // An adopted subscription outcome is written after its attempt ended in the
    // wait.
    if !stamped_by_end_of_attempt(checkpoint, &outcome)
        && !(checkpoint.checkpoint_kind == SUBSCRIPTION_WAIT_ADOPTED
            && outcome_state == AiRunState::WaitingSubscription)
    {
        return Ok(None);
    }
    Ok(Some(outcome))
}

async fn validate_budget_reservation(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    checkpoint: &AiRunCheckpointRetentionProjection,
) -> Result<Option<ValidatedBudget>, OrmPublicError> {
    let budget_id = checkpoint
        .budget_reservation_id
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut budgets = maintenance
        .query::<AiBudgetReservationRecord>()
        .filter(AiBudgetReservationRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(budget_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if budgets.len() != 1 {
        return Ok(None);
    }
    let budget = budgets.remove(0);
    if budget.session_id != session_id
        || budget.run_id != checkpoint.run_id
        || budget.attempt_id != checkpoint.attempt_id
        || budget.lease_generation != checkpoint.lease_generation
        || budget.provider_kind.trim().is_empty()
        || budget.provider_model.trim().is_empty()
        || budget.state != "committed"
        || budget.actual_runs != Some(1)
        || budget
            .reconciled_at
            .is_none_or(|at| at > checkpoint.created_at)
        || budget.created_at > checkpoint.created_at
    {
        return Ok(None);
    }
    Ok(Some(ValidatedBudget {
        id: budget_id,
        record: budget,
    }))
}
