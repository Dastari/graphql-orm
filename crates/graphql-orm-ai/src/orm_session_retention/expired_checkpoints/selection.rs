use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{OrderDirection, RetentionContext};
use uuid::Uuid;

use super::super::native_checkpoints;
use super::super::support::{
    PARKED_APPROVAL_WAIT_KIND, PROTECTED_RUN_CHECKPOINT_KINDS, RETENTION_BATCH_SIZE,
    RawCheckpointPurgeOutcome, bounded_retention_rows, checkpoint_attempts,
};
use super::super::validation::{checkpoint_fits_attempt, run_state_is_retention_closed};
use super::context::ExpiredCheckpointLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiRunCheckpointRecord, AiRunCheckpointRecordOrderField, AiRunCheckpointRecordWhereInput,
    AiRunCheckpointRetentionProjection, AiRunRecord, AiRunRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) struct SelectedExpiredCheckpoints {
    pub(super) terminal_runs: HashMap<Uuid, AiRunRecord>,
    pub(super) eligible: Vec<AiRunCheckpointRetentionProjection>,
}

pub(super) enum CandidateSelection {
    Ready(SelectedExpiredCheckpoints),
    Early(RawCheckpointPurgeOutcome),
}

struct TerminalRunScan {
    terminal_runs: HashMap<Uuid, AiRunRecord>,
    current_checkpoint_ids: HashSet<Uuid>,
    /// Closed runs that still point at their parked approval wait. They keep
    /// their own checkpoints and are not part of `terminal_runs`.
    parked_runs: usize,
}

enum TerminalRunScanOutcome {
    Ready(TerminalRunScan),
    Early(RawCheckpointPurgeOutcome),
}

pub(super) async fn select_expired_checkpoints(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    raw_cutoff: i64,
    limits: &ExpiredCheckpointLimits,
) -> Result<CandidateSelection, OrmPublicError> {
    let scan = match load_terminal_runs(maintenance, session_id, limits).await? {
        TerminalRunScanOutcome::Ready(scan) => scan,
        TerminalRunScanOutcome::Early(outcome) => return Ok(CandidateSelection::Early(outcome)),
    };
    collect_eligible_checkpoints(maintenance, raw_cutoff, limits, scan).await
}

/// Read-only check used when an ORM row policy is registered (so projections
/// cannot run): returns `true` only when an active/archived session actually
/// has closed runs with expired protected checkpoints, parked approval waits,
/// hidden current checkpoints, or a scan overflow that would need purging.
pub(super) async fn has_expired_checkpoint_candidates_under_row_policy(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    raw_cutoff: i64,
    limits: &ExpiredCheckpointLimits,
) -> Result<bool, OrmPublicError> {
    let maximum_runs = usize::try_from(limits.run_limit)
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
        limits.retention_query_page_size
    );
    if runs.overflowed {
        return Ok(true);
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
        }
        if run_state_is_retention_closed(state) {
            if let Some(checkpoint_id) = run.latest_checkpoint_id {
                let current = maintenance
                    .query::<AiRunCheckpointRecord>()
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
                if current.len() != 1 || current[0].checkpoint_kind == PARKED_APPROVAL_WAIT_KIND {
                    return Ok(true);
                }
            }
            terminal_runs.insert(run.id, run.state);
        }
    }
    if terminal_runs.is_empty() {
        return Ok(false);
    }
    let terminal_run_ids = terminal_runs.keys().copied().collect::<Vec<_>>();
    let protected_kinds = PROTECTED_RUN_CHECKPOINT_KINDS
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    for chunk in terminal_run_ids.chunks(RETENTION_BATCH_SIZE) {
        let batch = maintenance
            .query::<AiRunCheckpointRecord>()
            .filter(AiRunCheckpointRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                checkpoint_kind: Some(StringFilter {
                    in_list: Some(protected_kinds.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .order_by_fields([
                (
                    AiRunCheckpointRecordOrderField::CreatedAt,
                    OrderDirection::Asc,
                ),
                (AiRunCheckpointRecordOrderField::Id, OrderDirection::Asc),
            ])
            .internal_limit(limits.checkpoint_scan_limit)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        for checkpoint in batch {
            if checkpoint.created_at > raw_cutoff {
                break;
            }
            if current_checkpoint_ids.contains(&checkpoint.id) {
                continue;
            }
            if native_checkpoints::is_native(&checkpoint.checkpoint_kind)
                && terminal_runs.get(&checkpoint.run_id).map(String::as_str)
                    == Some("recovery_required")
            {
                continue;
            }
            return Ok(true);
        }
    }
    Ok(false)
}

async fn load_terminal_runs(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    limits: &ExpiredCheckpointLimits,
) -> Result<TerminalRunScanOutcome, OrmPublicError> {
    let maximum_runs = usize::try_from(limits.run_limit)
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
        limits.retention_query_page_size
    );
    if runs.overflowed {
        return Ok(TerminalRunScanOutcome::Early(
            RawCheckpointPurgeOutcome::Blocked,
        ));
    }
    let mut terminal_runs = HashMap::new();
    let mut current_checkpoint_ids = HashSet::new();
    let mut parked_runs = 0_usize;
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
        let mut points_at_parked_wait = false;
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
                return Ok(TerminalRunScanOutcome::Early(
                    RawCheckpointPurgeOutcome::Blocked,
                ));
            }
            let current = &current_checkpoints[0];
            let current_kind_is_protected =
                PROTECTED_RUN_CHECKPOINT_KINDS.contains(&current.checkpoint_kind.as_str());
            let current_kind_is_final = current.checkpoint_kind == "assistant_output_persisted";
            points_at_parked_wait = current.checkpoint_kind == PARKED_APPROVAL_WAIT_KIND;
            let current_shape_is_valid = if current_kind_is_final {
                current.assistant_message_id == Some(current.id)
            } else {
                (current_kind_is_protected || points_at_parked_wait)
                    && current.assistant_message_id.is_none()
            };
            // A checkpoint of the attempt that the run names has the run's
            // generation. Any other one belongs to an attempt whose row must
            // be readable: a retry, a resume or a restore came after it.
            let attempt_is_valid = if run.attempt_id == Some(current.attempt_id) {
                current.lease_generation == run.lease_generation
            } else {
                let attempts = checkpoint_attempts!(maintenance, [current]);
                attempts.contains_key(&current.attempt_id)
                    && checkpoint_fits_attempt(current, run.lease_generation, &attempts)
            };
            if current.id != checkpoint_id
                || current.run_id != run.id
                || current.attempt_id.is_nil()
                || !attempt_is_valid
                || current.budget_reservation_id.is_none()
                || current.checkpoint_hash.len() != 64
                || !current_shape_is_valid
            {
                return Ok(TerminalRunScanOutcome::Early(
                    RawCheckpointPurgeOutcome::Blocked,
                ));
            }
        }
        if run_state_is_retention_closed(state) {
            if points_at_parked_wait {
                parked_runs += 1;
            } else {
                terminal_runs.insert(run.id, run);
            }
        }
    }
    if terminal_runs.is_empty() {
        return Ok(TerminalRunScanOutcome::Early(nothing_eligible(parked_runs)));
    }
    Ok(TerminalRunScanOutcome::Ready(TerminalRunScan {
        terminal_runs,
        current_checkpoint_ids,
        parked_runs,
    }))
}

/// The outcome of a phase that found nothing to delete. A closed run that
/// points at its parked approval wait keeps checkpoints beyond their period,
/// which is reported as a block.
fn nothing_eligible(parked_runs: usize) -> RawCheckpointPurgeOutcome {
    if parked_runs == 0 {
        RawCheckpointPurgeOutcome::Noop
    } else {
        RawCheckpointPurgeOutcome::Blocked
    }
}

async fn collect_eligible_checkpoints(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    raw_cutoff: i64,
    limits: &ExpiredCheckpointLimits,
    scan: TerminalRunScan,
) -> Result<CandidateSelection, OrmPublicError> {
    let TerminalRunScan {
        terminal_runs,
        current_checkpoint_ids,
        parked_runs,
    } = scan;
    let terminal_run_ids = terminal_runs.keys().copied().collect::<Vec<_>>();
    let scan_cap = usize::try_from(limits.checkpoint_scan_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let protected_kinds = PROTECTED_RUN_CHECKPOINT_KINDS
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut checkpoints = Vec::new();
    for chunk in terminal_run_ids.chunks(RETENTION_BATCH_SIZE) {
        let mut batch = maintenance
            .project::<AiRunCheckpointRetentionProjection>()
            .filter(AiRunCheckpointRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                checkpoint_kind: Some(StringFilter {
                    in_list: Some(protected_kinds.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .order_by_fields([
                (
                    AiRunCheckpointRecordOrderField::CreatedAt,
                    OrderDirection::Asc,
                ),
                (AiRunCheckpointRecordOrderField::Id, OrderDirection::Asc),
            ])
            .internal_limit(limits.checkpoint_scan_limit)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        checkpoints.append(&mut batch);
    }
    if terminal_run_ids.len() > RETENTION_BATCH_SIZE {
        checkpoints.sort_by_key(|checkpoint| (checkpoint.created_at, checkpoint.id));
        checkpoints.truncate(scan_cap);
    }
    let maximum_checkpoints = usize::try_from(limits.checkpoint_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut eligible = Vec::with_capacity(maximum_checkpoints);
    let mut selected_ids = HashSet::new();
    for checkpoint in checkpoints {
        if checkpoint.created_at > raw_cutoff {
            break;
        }
        if current_checkpoint_ids.contains(&checkpoint.id) || selected_ids.contains(&checkpoint.id)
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
                return Ok(CandidateSelection::Early(
                    RawCheckpointPurgeOutcome::Blocked,
                ));
            }
            if group
                .iter()
                .any(|row| row.created_at > raw_cutoff || current_checkpoint_ids.contains(&row.id))
            {
                continue;
            }
            // A native source/outcome pair is one atomic retention unit.
            // Respect the configured row cap; a cap of one cannot purge a pair.
            if group.len() > maximum_checkpoints {
                return Ok(CandidateSelection::Early(
                    RawCheckpointPurgeOutcome::Blocked,
                ));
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
        return Ok(CandidateSelection::Early(nothing_eligible(parked_runs)));
    }
    Ok(CandidateSelection::Ready(SelectedExpiredCheckpoints {
        terminal_runs,
        eligible,
    }))
}
