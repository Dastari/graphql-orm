use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::ConditionalUpdateOutcome;
use uuid::Uuid;

use super::support::{RETENTION_BATCH_SIZE, bounded_retention_rows, delete_ids_exact};
use super::validation::tool_call_state_is_terminal;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::closed_wait_state;
use crate::persistence::*;
use crate::{AiOrmBackend, AiRunState};

/// Deletes the subscription waits of a session whose runs are all closed.
///
/// A wait can still be open then: its run closed, or gave up its lease, before
/// it used the outcome. Nothing can use it any more, so it goes as well, unless
/// a worker holds it.
///
/// While row filtering cannot be excluded, visible waiters are left in place
/// and reported as blocked so deleting a waiter can never orphan a hidden
/// adoption (#1568). On an unfiltered handle, any orphaned adoption whose waiter
/// was already removed by an earlier pass is settled and deleted as well.
pub(super) async fn purge_terminal_subscription_waits(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    run_limit: i64,
    page_size: i64,
    now: i64,
    filtering_excluded: bool,
) -> Result<bool, OrmPublicError> {
    let waiters = tx
        .query::<AiSubscriptionWaiterRecord>()
        .filter(AiSubscriptionWaiterRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(page_size)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if !filtering_excluded {
        return Ok(waiters.is_empty());
    }
    let page_was_full = i64::try_from(waiters.len()).ok() == Some(page_size);
    let run_ids = waiters
        .iter()
        .map(|waiter| waiter.run_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut runs_by_id = HashMap::with_capacity(run_ids.len());
    for chunk in run_ids.chunks(RETENTION_BATCH_SIZE) {
        let rows = tx
            .query::<AiRunRecord>()
            .filter(AiRunRecordWhereInput {
                id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(
                i64::try_from(chunk.len())
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
            )
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        for run in rows {
            runs_by_id.insert(run.id, run);
        }
    }
    let call_ids = waiters
        .iter()
        .map(|waiter| waiter.tool_call_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut calls_by_id = HashMap::with_capacity(call_ids.len());
    for chunk in call_ids.chunks(RETENTION_BATCH_SIZE) {
        let rows = tx
            .query::<AiToolCallRecord>()
            .filter(AiToolCallRecordWhereInput {
                id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(
                i64::try_from(chunk.len())
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
            )
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        for call in rows {
            calls_by_id.insert(call.id, call);
        }
    }
    let waiter_ids = waiters.iter().map(|waiter| waiter.id).collect::<Vec<_>>();
    let mut adoptions_by_waiter: HashMap<Uuid, Vec<AiSubscriptionWaitAdoptionRecord>> =
        HashMap::with_capacity(waiter_ids.len());
    for chunk in waiter_ids.chunks(RETENTION_BATCH_SIZE) {
        let cap = chunk
            .len()
            .checked_mul(2)
            .and_then(|limit| i64::try_from(limit).ok())
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let rows = tx
            .query::<AiSubscriptionWaitAdoptionRecord>()
            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                waiter_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(cap)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if i64::try_from(rows.len()).ok() == Some(cap) {
            return Ok(false);
        }
        for adoption in rows {
            adoptions_by_waiter
                .entry(adoption.waiter_id)
                .or_default()
                .push(adoption);
        }
    }
    let mut adoption_ids_to_delete = Vec::new();
    let mut waiter_ids_to_delete = Vec::with_capacity(waiters.len());
    let mut blocked = false;
    for waiter in waiters {
        let run = runs_by_id
            .get(&waiter.run_id)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let call = calls_by_id
            .get(&waiter.tool_call_id)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let state = AiRunState::from_persisted(&run.state)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if run.session_id != session_id
            || call.run_id != run.id
            || !(state.is_terminal() || state == AiRunState::RecoveryRequired)
            || !tool_call_state_is_terminal(&call.state)
            || call.payload_purged_at.is_none()
            || call.protected_arguments.is_some()
            || call.protected_result.is_some()
        {
            blocked = true;
            break;
        }
        let adoptions = adoptions_by_waiter
            .get(&waiter.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let adoption_state = adoptions.first().map(|adoption| adoption.state.as_str());
        let closed = match waiter.state.as_str() {
            "cancelled" | "failed" | "recovery_required" => true,
            "adopted" if adoption_state == Some("consumed") => true,
            _ => closed_wait_state(&waiter, adoption_state, now).is_some(),
        };
        if adoptions.len() > 1 || !closed {
            blocked = true;
            break;
        }
        if let Some(adoption) = adoptions.first() {
            adoption_ids_to_delete.push(adoption.id);
        }
        waiter_ids_to_delete.push(waiter.id);
    }
    delete_ids_exact::<AiSubscriptionWaitAdoptionRecord>(tx, &adoption_ids_to_delete).await?;
    delete_ids_exact::<AiSubscriptionWaiterRecord>(tx, &waiter_ids_to_delete).await?;
    if blocked {
        return Ok(false);
    }
    if page_was_full {
        let remaining = tx
            .query::<AiSubscriptionWaiterRecord>()
            .filter(AiSubscriptionWaiterRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if !remaining.is_empty() {
            return Ok(false);
        }
    }
    purge_orphaned_subscription_wait_adoptions(tx, session_id, run_limit, page_size).await
}

/// Settles and removes any `AiSubscriptionWaitAdoptionRecord` belonging to a
/// deleting session's closed runs whose parent waiter row was already deleted
/// by an earlier filtered pass (#1568). Runs only when row filtering is
/// excluded.
async fn purge_orphaned_subscription_wait_adoptions(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    run_limit: i64,
    page_size: i64,
) -> Result<bool, OrmPublicError> {
    let maximum_runs =
        usize::try_from(run_limit).map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let runs = bounded_retention_rows!(
        tx,
        AiRunRecord,
        AiRunRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_runs,
        page_size
    );
    if runs.overflowed {
        return Ok(false);
    }
    if runs.rows.is_empty() {
        return Ok(true);
    }
    let runs_by_id = runs
        .rows
        .into_iter()
        .map(|run| (run.id, run))
        .collect::<HashMap<_, _>>();
    let run_ids = runs_by_id.keys().copied().collect::<Vec<_>>();
    let mut orphaned_ids = Vec::new();
    let mut more_remain = false;
    let mut blocked = false;
    'chunks: for chunk in run_ids.chunks(RETENTION_BATCH_SIZE) {
        let adoptions = tx
            .query::<AiSubscriptionWaitAdoptionRecord>()
            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .internal_limit(page_size)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if i64::try_from(adoptions.len()).ok() == Some(page_size) {
            more_remain = true;
        }
        for adoption in adoptions {
            let Some(run) = runs_by_id.get(&adoption.run_id) else {
                blocked = true;
                break 'chunks;
            };
            let state = AiRunState::from_persisted(&run.state)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
            if run.session_id != session_id
                || !(state.is_terminal() || state == AiRunState::RecoveryRequired)
                || run.lease_owner.is_some()
                || run.lease_expires_at.is_some()
            {
                blocked = true;
                break 'chunks;
            }
            if tx
                .find_by_id::<AiSubscriptionWaiterRecord>(&adoption.waiter_id)
                .await
                .map_err(OrmPublicError::from)?
                .is_some()
            {
                blocked = true;
                break 'chunks;
            }
            let Some(call) = tx
                .find_by_id::<AiToolCallRecord>(&adoption.tool_call_id)
                .await
                .map_err(OrmPublicError::from)?
            else {
                blocked = true;
                break 'chunks;
            };
            if call.run_id != run.id
                || !tool_call_state_is_terminal(&call.state)
                || call.payload_purged_at.is_none()
                || call.protected_arguments.is_some()
                || call.protected_result.is_some()
            {
                blocked = true;
                break 'chunks;
            }
            match adoption.state.as_str() {
                "queued" | "claimed" => {
                    let settled = tx
                        .compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                            &adoption.id,
                            adoption.row_version,
                            AiSubscriptionWaitAdoptionRecordWhereInput::default(),
                            UpdateAiSubscriptionWaitAdoptionRecordInput {
                                state: Some("recovery_required".to_owned()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(settled, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    orphaned_ids.push(adoption.id);
                }
                "consumed" | "cancelled" | "failed" | "recovery_required" => {
                    orphaned_ids.push(adoption.id);
                }
                _ => {
                    blocked = true;
                    break 'chunks;
                }
            }
        }
    }
    delete_ids_exact::<AiSubscriptionWaitAdoptionRecord>(tx, &orphaned_ids).await?;
    Ok(!blocked && !more_remain)
}

pub(super) async fn purge_native_candidate_payload(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    call: &AiToolCallRecord,
    now: i64,
) -> Result<bool, OrmPublicError> {
    let Some(candidate) = tx
        .find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(false);
    };
    if candidate.run_id != call.run_id
        || !tool_call_state_is_terminal(&call.state)
        || match candidate.state.as_str() {
            "finalized" => {
                candidate.lease_generation <= 0
                    || candidate.lease_generation > call.lease_generation
                    || candidate.final_approval_id.is_none()
                    || candidate.final_approval_id != call.approval_id
                    || candidate.settled_checkpoint_id.is_none()
                    || candidate.finalized_at.is_none()
            }
            "abandoned" => {
                candidate.lease_generation != call.lease_generation
                    || candidate.final_approval_id.is_some()
                    || call.approval_id.is_some()
                    || call.state != "cancelled"
            }
            _ => true,
        }
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if candidate.payload_purged_at.is_some() {
        if candidate.protected_preparation.is_some()
            || candidate.protected_control_receipt.is_some()
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        return Ok(false);
    }
    if candidate.protected_preparation.is_none() {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if candidate.state == "finalized" {
        let source_id = candidate
            .settled_checkpoint_id
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let sources = tx
            .query::<AiRunCheckpointRecord>()
            .filter(AiRunCheckpointRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(source_id),
                    ..Default::default()
                }),
                run_id: Some(UuidFilter {
                    eq: Some(candidate.run_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        let source = sources
            .first()
            .filter(|_| sources.len() == 1)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let approval_id = candidate
            .final_approval_id
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let approval = tx
            .find_by_id::<AiApprovalRecord>(&approval_id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        // Approval resume refences the call. Its candidate and settled provider
        // source retain the original attempt, generation and budget evidence.
        if source.checkpoint_kind != "native_approval_provider_turn_persisted"
            || source.run_id != candidate.run_id
            || source.attempt_id != candidate.attempt_id
            || source.lease_generation != candidate.lease_generation
            || source.budget_reservation_id != Some(candidate.budget_reservation_id)
            || call.budget_reservation_id != source.budget_reservation_id
            || call.provider_response_id != source.provider_response_id
            || approval.tool_call_id != call.id
            || approval.binding_hash != candidate.binding_hash
            || approval.action_preview_hash != candidate.preview_hash
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }
    if !matches!(
        tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
            &candidate.id,
            candidate.row_version,
            AiNativeApprovalCandidateRecordWhereInput::default(),
            UpdateAiNativeApprovalCandidateRecordInput {
                protected_preparation: Some(None),
                protected_control_receipt: Some(None),
                payload_purged_at: Some(Some(now)),
                ..Default::default()
            }
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(true)
}
