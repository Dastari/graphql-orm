use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::support::{RETENTION_BATCH_SIZE, bounded_retention_rows, checkpoint_attempts};
use super::super::validation::{
    checkpoint_fits_attempt, proposal_state_is_terminal, run_owner_matches_session,
    run_state_is_retention_closed,
};
use super::context::PruneLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiContextCheckpointRecord,
    AiContextCheckpointRecordWhereInput, AiInboxEventRecord, AiInboxEventRecordWhereInput,
    AiMessageRecord, AiMessageRecordWhereInput, AiProposalRecord, AiProposalRecordWhereInput,
    AiRunCheckpointRecordWhereInput, AiRunCheckpointRetentionProjection, AiRunRecord,
    AiRunRecordWhereInput, AiSessionEventRecord, AiSessionEventRecordWhereInput, AiSessionRecord,
    UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

#[derive(Default)]
pub(super) struct RunCheckpointClearOutcome {
    pub(super) run_checkpoint_references_cleared: usize,
    pub(super) run_checkpoint_purge_ready: bool,
    pub(super) run_checkpoint_purge_blocked: bool,
}

pub(super) async fn clear_deleting_run_checkpoint_references(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &PruneLimits,
    now: i64,
    filtering_excluded: bool,
) -> Result<RunCheckpointClearOutcome, OrmPublicError> {
    let mut outcome = RunCheckpointClearOutcome::default();
    let remaining_events = tx
        .query::<AiSessionEventRecord>()
        .filter(AiSessionEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_context = tx
        .query::<AiContextCheckpointRecord>()
        .filter(AiContextCheckpointRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_inbox = tx
        .query::<AiInboxEventRecord>()
        .filter(AiInboxEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            payload_purged_at: Some(IntFilter {
                is_null: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let maximum_proposals = usize::try_from(limits.proposal_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let remaining_proposals = bounded_retention_rows!(
        tx,
        AiProposalRecord,
        AiProposalRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_proposals,
        limits.retention_query_page_size
    );
    let proposals_are_exhausted = !remaining_proposals.overflowed
        && remaining_proposals.rows.iter().all(|proposal| {
            proposal.session_id == session.id
                && proposal.payload_purged_at.is_some()
                && proposal.protected_payload.is_none()
                && proposal.source_references.is_none()
                && proposal_state_is_terminal(proposal, now)
        });
    let remaining_message_content = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            content_purged_at: Some(IntFilter {
                is_null: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_attachments = tx
        .query::<AiAttachmentRecord>()
        .filter(AiAttachmentRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if remaining_events.is_empty()
        && remaining_inbox.is_empty()
        && remaining_context.is_empty()
        && proposals_are_exhausted
        && remaining_message_content.is_empty()
        && remaining_attachments.is_empty()
    {
        // Never clear checkpoint pointers, delete append-only checkpoints, or
        // finalize a deleting session while an ORM row policy or database
        // row-level security may hide linked rows (#1568).
        if !filtering_excluded {
            outcome.run_checkpoint_purge_blocked = true;
            return Ok(outcome);
        }
        let maximum_runs = usize::try_from(limits.run_limit)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let runs = bounded_retention_rows!(
            tx,
            AiRunRecord,
            AiRunRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session.id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            maximum_runs,
            limits.retention_query_page_size
        );
        if runs
            .rows
            .iter()
            .any(|run| !run_owner_matches_session(run, session))
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        let runs_are_bounded = !runs.overflowed;
        let runs_are_terminal = runs.rows.iter().all(|run| {
            run.id != Uuid::nil()
                && run.session_id == session.id
                && run.lease_generation >= 0
                && AiRunState::from_persisted(&run.state).is_some_and(run_state_is_retention_closed)
        });
        if runs_are_bounded && runs_are_terminal {
            let checkpoint_ids = runs
                .rows
                .iter()
                .filter_map(|run| run.latest_checkpoint_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let mut checkpoints_by_id = HashMap::with_capacity(checkpoint_ids.len());
            for chunk in checkpoint_ids.chunks(RETENTION_BATCH_SIZE) {
                let rows = tx
                    .project::<AiRunCheckpointRetentionProjection>()
                    .filter(AiRunCheckpointRecordWhereInput {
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
                for checkpoint in rows {
                    checkpoints_by_id.insert(checkpoint.id, checkpoint);
                }
            }
            let attempts = checkpoint_attempts!(tx, checkpoints_by_id.values());
            for run in runs.rows {
                let Some(checkpoint_id) = run.latest_checkpoint_id else {
                    continue;
                };
                if let Some(checkpoint) = checkpoints_by_id.get(&checkpoint_id) {
                    if checkpoint.id != checkpoint_id
                        || checkpoint.run_id != run.id
                        || checkpoint.attempt_id.is_nil()
                        || !checkpoint_fits_attempt(checkpoint, run.lease_generation, &attempts)
                        || checkpoint.checkpoint_kind.trim().is_empty()
                        || checkpoint.checkpoint_kind.len() > 128
                        || checkpoint.checkpoint_hash.trim().is_empty()
                        || checkpoint.checkpoint_hash.len() > 512
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                } else if !(filtering_excluded
                    && matches!(run.state.as_str(), "recovery_required" | "cancelled"))
                {
                    return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                }
                let updated = tx
                    .compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        UpdateAiRunRecordInput {
                            latest_checkpoint_id: Some(None),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                outcome.run_checkpoint_references_cleared += 1;
            }
            outcome.run_checkpoint_purge_ready = true;
        } else {
            outcome.run_checkpoint_purge_blocked = true;
        }
    }
    Ok(outcome)
}
