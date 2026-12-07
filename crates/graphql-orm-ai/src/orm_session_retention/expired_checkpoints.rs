use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationLimit, OrderDirection, RetentionPurgeOutcome};
use uuid::Uuid;

use super::checkpoints::purge_checkpoint_rows;
use super::native_checkpoints;
use super::service::OrmAiSessionRetentionService;
use super::support::{
    BoundedRetentionRows, PROTECTED_RUN_CHECKPOINT_KINDS, RawCheckpointPurgeOutcome,
    bounded_retention_rows, retention_query_page_size,
};
use super::validation::{
    approval_state_is_terminal, run_state_is_retention_closed, session_scope,
    tool_approval_states_match, tool_call_state_is_terminal, valid_policy, validate_approval,
    validate_session, validate_tool_call, validate_tool_step,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
use crate::{AiError, AiRunState};

impl OrmAiSessionRetentionService {
    pub(super) async fn purge_expired_run_checkpoints(
        &self,
        session_id: Uuid,
        now: i64,
    ) -> Result<RawCheckpointPurgeOutcome, AiError> {
        let retention_query_page_size = retention_query_page_size(&self.database)?;
        let run_limit = i64::try_from(self.limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        let tool_call_limit = i64::try_from(self.limits.maximum_tool_calls_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid tool-call limit".to_owned()))?;
        let approval_limit = i64::try_from(self.limits.maximum_approvals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid approval limit".to_owned()))?;
        let checkpoint_limit = i64::try_from(self.limits.maximum_run_checkpoints_per_session)
            .map_err(|_| {
                AiError::InvalidConfiguration("invalid run checkpoint limit".to_owned())
            })?;
        let checkpoint_scan_limit = checkpoint_limit.checked_add(run_limit).ok_or_else(|| {
            AiError::InvalidConfiguration("invalid run checkpoint scan limit".to_owned())
        })?;
        self.database
            .retention_transaction(move |maintenance| {
                Box::pin(async move {
                    let sessions = maintenance
                        .query::<AiSessionRecord>()
                        .filter(AiSessionRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if sessions.len() != 1 {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let session = &sessions[0];
                    validate_session(session)?;
                    let scope = session_scope(session);
                    let exact_scope_key = crate::ai_scope_key(&scope);
                    let policies = maintenance
                        .query::<AiRetentionPolicyRecord>()
                        .filter(AiRetentionPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(exact_scope_key.clone()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if policies.len() > 1 {
                        return Err(OrmPublicError::new(
                            OrmErrorCode::AuthorizationMisconfigured,
                        ));
                    }
                    let Some(policy) = policies.into_iter().next() else {
                        return Ok(RawCheckpointPurgeOutcome::NotApplicable);
                    };
                    if !valid_policy(&policy, &scope, &exact_scope_key) {
                        return Ok(RawCheckpointPurgeOutcome::NotApplicable);
                    }
                    if session.state == "deleting" {
                        let deleted_at = session
                            .deleted_at
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let deletion_cutoff = deleted_at
                            .checked_add(policy.deleted_content_purge_seconds)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if deletion_cutoff <= now {
                            return Ok(RawCheckpointPurgeOutcome::NotApplicable);
                        }
                    }
                    let raw_cutoff = now
                        .checked_sub(policy.raw_payload_retention_seconds)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;

                    let maximum_runs = usize::try_from(run_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let runs = bounded_retention_rows!(
                        maintenance,
                        AiRunRecord,
                        AiRunRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        maximum_runs,
                        retention_query_page_size
                    );
                    if runs.overflowed {
                        return Ok(RawCheckpointPurgeOutcome::Blocked);
                    }
                    let mut terminal_runs = HashMap::new();
                    let mut current_checkpoint_ids = HashSet::new();
                    for run in runs.rows {
                        let state = AiRunState::from_persisted(&run.state)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if run.id.is_nil()
                            || run.session_id != session_id
                            || run.lease_generation < 0
                            || run.latest_checkpoint_id.is_some_and(|id| id.is_nil())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        if let Some(checkpoint_id) = run.latest_checkpoint_id {
                            current_checkpoint_ids.insert(checkpoint_id);
                            let current_checkpoints = maintenance
                                .project::<AiRunCheckpointRetentionProjection>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    id: Some(UuidFilter {
                                        eq: Some(checkpoint_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(2)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if current_checkpoints.len() != 1 {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            let current = &current_checkpoints[0];
                            let current_kind_is_protected = PROTECTED_RUN_CHECKPOINT_KINDS
                                .contains(&current.checkpoint_kind.as_str());
                            let current_kind_is_final =
                                current.checkpoint_kind == "assistant_output_persisted";
                            let current_shape_is_valid = if current_kind_is_final {
                                current.assistant_message_id == Some(current.id)
                            } else {
                                current_kind_is_protected && current.assistant_message_id.is_none()
                            };
                            if current.id != checkpoint_id
                                || current.run_id != run.id
                                || current.attempt_id.is_nil()
                                || run.attempt_id != Some(current.attempt_id)
                                || current.lease_generation != run.lease_generation
                                || current.budget_reservation_id.is_none()
                                || current.checkpoint_hash.len() != 64
                                || !current_shape_is_valid
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                        }
                        if run_state_is_retention_closed(state) {
                            terminal_runs.insert(run.id, run);
                        }
                    }
                    if terminal_runs.is_empty() {
                        return Ok(RawCheckpointPurgeOutcome::Noop);
                    }

                    let checkpoints = maintenance
                        .project::<AiRunCheckpointRetentionProjection>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            run_id: Some(UuidFilter {
                                in_list: Some(terminal_runs.keys().copied().collect()),
                                ..Default::default()
                            }),
                            checkpoint_kind: Some(StringFilter {
                                in_list: Some(
                                    PROTECTED_RUN_CHECKPOINT_KINDS
                                        .iter()
                                        .map(ToString::to_string)
                                        .collect(),
                                ),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiRunCheckpointRecordOrderByInput {
                            created_at: Some(OrderDirection::Asc),
                            id: Some(OrderDirection::Asc),
                        })
                        .internal_limit(checkpoint_scan_limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let maximum_checkpoints = usize::try_from(checkpoint_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let mut eligible = Vec::with_capacity(maximum_checkpoints);
                    let mut selected_ids = HashSet::new();
                    for checkpoint in checkpoints {
                        if checkpoint.created_at > raw_cutoff {
                            break;
                        }
                        if current_checkpoint_ids.contains(&checkpoint.id)
                            || selected_ids.contains(&checkpoint.id)
                        {
                            continue;
                        }
                        if native_checkpoints::is_native(&checkpoint.checkpoint_kind) {
                            let run = terminal_runs
                                .get(&checkpoint.run_id)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if run.state == "recovery_required" {
                                continue;
                            }
                            let group = native_checkpoints::group(maintenance, &checkpoint).await?;
                            if group.is_empty() {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            if group.iter().any(|row| {
                                row.created_at > raw_cutoff
                                    || current_checkpoint_ids.contains(&row.id)
                            }) {
                                continue;
                            }
                            // A native source/outcome pair is one atomic retention unit.
                            // Respect the configured row cap; a cap of one cannot purge a pair.
                            if group.len() > maximum_checkpoints {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            if eligible.len() + group.len() > maximum_checkpoints {
                                break;
                            }
                            for row in group {
                                selected_ids.insert(row.id);
                                eligible.push(row);
                            }
                        } else {
                            selected_ids.insert(checkpoint.id);
                            eligible.push(checkpoint);
                        }
                        if eligible.len() == maximum_checkpoints {
                            break;
                        }
                    }
                    if eligible.is_empty() {
                        return Ok(RawCheckpointPurgeOutcome::Noop);
                    }

                    let eligible_run_ids = eligible
                        .iter()
                        .map(|checkpoint| checkpoint.run_id)
                        .collect::<HashSet<_>>();
                    let maximum_calls = usize::try_from(tool_call_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let calls = bounded_retention_rows!(
                        maintenance,
                        AiToolCallRecord,
                        AiToolCallRecordWhereInput {
                            run_id: Some(UuidFilter {
                                in_list: Some(eligible_run_ids.iter().copied().collect()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        maximum_calls,
                        retention_query_page_size
                    );
                    if calls.overflowed {
                        return Ok(RawCheckpointPurgeOutcome::Blocked);
                    }
                    let maximum_approvals = usize::try_from(approval_limit)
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
                                    eq: Some(session_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            maximum_approvals,
                            retention_query_page_size
                        )
                    };
                    if approvals.overflowed {
                        return Ok(RawCheckpointPurgeOutcome::Blocked);
                    }
                    let calls_by_id = calls
                        .rows
                        .iter()
                        .map(|call| (call.id, call))
                        .collect::<HashMap<_, _>>();
                    let approvals_by_id = approvals
                        .rows
                        .iter()
                        .map(|approval| (approval.id, approval))
                        .collect::<HashMap<_, _>>();
                    let eligible_run_ids = eligible_run_ids.into_iter().collect::<Vec<_>>();
                    for call in &calls.rows {
                        validate_tool_call(call, &eligible_run_ids)?;
                    }

                    let mut validated_native_groups = HashSet::new();
                    for checkpoint in &eligible {
                        let Some(run) = terminal_runs.get(&checkpoint.run_id) else {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        };
                        if native_checkpoints::is_native(&checkpoint.checkpoint_kind) {
                            let group_key = (checkpoint.run_id, checkpoint.budget_reservation_id);
                            if validated_native_groups.insert(group_key)
                                && !native_checkpoints::validate(
                                    maintenance,
                                    checkpoint,
                                    run,
                                    session_id,
                                    raw_cutoff,
                                    &calls.rows,
                                    &approvals_by_id,
                                )
                                .await?
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            continue;
                        }
                        if checkpoint.id.is_nil()
                            || checkpoint.attempt_id.is_nil()
                            || checkpoint.lease_generation <= 0
                            || checkpoint.lease_generation > run.lease_generation
                            || !PROTECTED_RUN_CHECKPOINT_KINDS
                                .contains(&checkpoint.checkpoint_kind.as_str())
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
                            return Ok(RawCheckpointPurgeOutcome::Blocked);
                        }
                        let attempt = &attempts[0];
                        if attempt.id != checkpoint.attempt_id
                            || attempt.run_id != checkpoint.run_id
                            || attempt.lease_generation != checkpoint.lease_generation
                            || attempt.worker_id.trim().is_empty()
                            || attempt.worker_id.len() > 256
                            || attempt.worker_id.chars().any(char::is_control)
                            || attempt.claimed_at > checkpoint.created_at
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        let outcomes = maintenance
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
                            return Ok(RawCheckpointPurgeOutcome::Blocked);
                        }
                        let outcome = &outcomes[0];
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
                            || outcome.finished_at < checkpoint.created_at
                            || !matches!(
                                outcome_state,
                                AiRunState::Queued
                                    | AiRunState::RetryScheduled
                                    | AiRunState::RecoveryRequired
                                    | AiRunState::Completed
                                    | AiRunState::Failed
                                    | AiRunState::Cancelled
                            )
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        let budget_id = checkpoint
                            .budget_reservation_id
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let budgets = maintenance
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
                            return Ok(RawCheckpointPurgeOutcome::Blocked);
                        }
                        let budget = &budgets[0];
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
                            return Ok(RawCheckpointPurgeOutcome::Blocked);
                        }

                        let relevant_calls = calls
                            .rows
                            .iter()
                            .filter(|call| {
                                call.run_id == checkpoint.run_id
                                    && call.lease_generation == checkpoint.lease_generation
                                    && call.provider_response_id == checkpoint.provider_response_id
                                    && call.budget_reservation_id == Some(budget_id)
                            })
                            .collect::<Vec<_>>();
                        if checkpoint.checkpoint_kind == "provider_turn_persisted"
                            && relevant_calls.is_empty()
                        {
                            let final_checkpoints = maintenance
                                .project::<AiRunCheckpointRetentionProjection>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    run_id: Some(UuidFilter {
                                        eq: Some(checkpoint.run_id),
                                        ..Default::default()
                                    }),
                                    checkpoint_kind: Some(StringFilter {
                                        eq: Some("assistant_output_persisted".to_owned()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(2)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if final_checkpoints.len() != 1 {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            let final_checkpoint = &final_checkpoints[0];
                            let Some(message_id) = final_checkpoint.assistant_message_id else {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            };
                            let expected_final_hash = crate::orm_runs::final_output_checkpoint_hash(
                                crate::AiRunId(final_checkpoint.run_id),
                                final_checkpoint.attempt_id,
                                final_checkpoint.lease_generation,
                                message_id,
                                final_checkpoint.provider_response_id.as_deref(),
                                budget_id,
                            );
                            if run.latest_checkpoint_id != Some(final_checkpoint.id)
                                || final_checkpoint.run_id != checkpoint.run_id
                                || final_checkpoint.attempt_id != checkpoint.attempt_id
                                || final_checkpoint.lease_generation != checkpoint.lease_generation
                                || final_checkpoint.provider_response_id
                                    != checkpoint.provider_response_id
                                || final_checkpoint.budget_reservation_id != Some(budget_id)
                                || final_checkpoint.created_at < checkpoint.created_at
                                || final_checkpoint.created_at > outcome.finished_at
                                || final_checkpoint.checkpoint_hash != expected_final_hash
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            let messages = maintenance
                                .query::<AiMessageRecord>()
                                .filter(AiMessageRecordWhereInput {
                                    id: Some(UuidFilter {
                                        eq: Some(message_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(2)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if messages.len() != 1 {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            let message = &messages[0];
                            let message_content_shape_is_valid =
                                if message.content_purged_at.is_some() {
                                    message.protected_preview.is_none() && message.block_count == 0
                                } else {
                                    message.protected_preview.is_some()
                                        && (1..=4_096).contains(&message.block_count)
                                };
                            if message.id != message_id
                                || message.session_id != session_id
                                || message.run_id != Some(checkpoint.run_id)
                                || message.sequence <= 0
                                || message.sequence > session.message_head
                                || message.message_role != "assistant"
                                || message.provider_kind.as_deref()
                                    != Some(budget.provider_kind.as_str())
                                || message.provider_model.as_deref()
                                    != Some(budget.provider_model.as_str())
                                || message.completion_state != "complete"
                                || message
                                    .finalized_at
                                    .is_none_or(|at| at > final_checkpoint.created_at)
                                || message.created_at > final_checkpoint.created_at
                                || !message_content_shape_is_valid
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                        }
                        if (checkpoint.checkpoint_kind == "tool_batch_persisted"
                            && relevant_calls.is_empty())
                            || (checkpoint.checkpoint_kind == "supervised_tool_batch_persisted"
                                && relevant_calls.len() != 1)
                        {
                            return Ok(RawCheckpointPurgeOutcome::Blocked);
                        }
                        let mut relevant_call_ids = HashSet::new();
                        for call in relevant_calls {
                            if !tool_call_state_is_terminal(&call.state)
                                || call.completed_at.is_none_or(|at| at > raw_cutoff)
                                || call.payload_purged_at.is_none()
                                || call.protected_arguments.is_some()
                                || call.protected_result.is_some()
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            let steps = maintenance
                                .query::<AiRunStepRecord>()
                                .filter(AiRunStepRecordWhereInput {
                                    id: Some(UuidFilter {
                                        eq: Some(call.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(2)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if steps.len() != 1 {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            validate_tool_step(&steps[0], call)?;
                            let approval = call
                                .approval_id
                                .and_then(|approval_id| approvals_by_id.get(&approval_id))
                                .copied();
                            if call.approval_id.is_some() != approval.is_some()
                                || !tool_approval_states_match(call, approval)
                                || approval.is_some_and(|approval| {
                                    approval.tool_call_id != call.id
                                        || !approval_state_is_terminal(&approval.state)
                                        || approval.payload_purged_at.is_none()
                                        || approval.protected_resource_bindings.is_some()
                                        || approval.protected_action_preview.is_some()
                                })
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                            if let Some(approval) = approval {
                                validate_approval(approval, session_id)?;
                            }
                            relevant_call_ids.insert(call.id);
                        }
                        for approval in &approvals.rows {
                            if !relevant_call_ids.contains(&approval.tool_call_id) {
                                continue;
                            }
                            validate_approval(approval, session_id)?;
                            let call = calls_by_id.get(&approval.tool_call_id).copied();
                            if call.is_none_or(|call| call.approval_id != Some(approval.id))
                                || !approval_state_is_terminal(&approval.state)
                                || approval.payload_purged_at.is_none()
                                || approval.protected_resource_bindings.is_some()
                                || approval.protected_action_preview.is_some()
                            {
                                return Ok(RawCheckpointPurgeOutcome::Blocked);
                            }
                        }
                    }

                    let checkpoint_ids = eligible
                        .into_iter()
                        .map(|checkpoint| checkpoint.id)
                        .collect::<Vec<_>>();
                    let maximum = u32::try_from(checkpoint_ids.len())
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let purge = purge_checkpoint_rows(
                        maintenance,
                        AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                in_list: Some(checkpoint_ids),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        MutationLimit::new(maximum)?,
                    )
                    .await?;
                    let RetentionPurgeOutcome::Purged { affected } = purge else {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    };
                    if affected != maximum {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    maintenance
                        .insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: "system".to_owned(),
                            actor_subject: "session-retention".to_owned(),
                            action: "purge_expired_run_checkpoints".to_owned(),
                            resource_kind: "ai_session".to_owned(),
                            resource_reference: session_id.to_string(),
                            outcome: "allowed".to_owned(),
                            reason_code: "scope_retention_expired".to_owned(),
                            correlation_id: Uuid::new_v4().to_string(),
                            causation_id: None,
                            policy_version: Some(format!("{}:{}", policy.id, policy.row_version)),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok(RawCheckpointPurgeOutcome::Deleted(
                        usize::try_from(affected)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                    ))
                })
            })
            .await
            .map_err(map_transaction)
    }
}
