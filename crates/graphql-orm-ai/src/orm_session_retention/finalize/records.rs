use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::support::{RETENTION_BATCH_SIZE, bounded_retention_rows};
use super::super::validation::{run_owner_matches_session, run_state_is_retention_closed};
use super::context::FinalizeLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord,
    AiMessageRecordWhereInput, AiRunCheckpointRecordWhereInput, AiRunCheckpointRetentionProjection,
    AiRunRecord, AiRunRecordWhereInput, AiSessionRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) async fn verify_messages_purged(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    session: &AiSessionRecord,
    limits: &FinalizeLimits,
) -> Result<bool, OrmPublicError> {
    let maximum_messages = usize::try_from(limits.message_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut messages = bounded_retention_rows!(
        tx,
        AiMessageRecord,
        AiMessageRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_messages,
        limits.retention_query_page_size
    );
    if messages.overflowed || i64::try_from(messages.rows.len()).ok() != Some(session.message_head)
    {
        return Ok(false);
    }
    messages
        .rows
        .sort_by_key(|message| (message.sequence, message.id));
    for (index, message) in messages.rows.iter().enumerate() {
        let expected_sequence = i64::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(1));
        if message.id.is_nil()
            || message.session_id != session_id
            || Some(message.sequence) != expected_sequence
            || message.protected_preview.is_some()
            || message.block_count != 0
            || message.content_purged_at.is_none()
            || message.completion_state != "complete"
            || message.finalized_at.is_none()
        {
            return Ok(false);
        }
        let blocks = tx
            .query::<AiMessageBlockRecord>()
            .filter(AiMessageBlockRecordWhereInput {
                message_id: Some(UuidFilter {
                    eq: Some(message.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if !blocks.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) async fn verify_runs_closed(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &FinalizeLimits,
) -> Result<bool, OrmPublicError> {
    let session_id = session.id;
    let maximum_runs = usize::try_from(limits.run_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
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
        limits.retention_query_page_size
    );
    if runs
        .rows
        .iter()
        .any(|run| !run_owner_matches_session(run, session))
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if runs.overflowed
        || runs.rows.iter().any(|run| {
            run.id.is_nil()
                || run.session_id != session_id
                || run.lease_generation < 0
                || run.latest_checkpoint_id.is_some()
                || !AiRunState::from_persisted(&run.state)
                    .is_some_and(run_state_is_retention_closed)
        })
    {
        return Ok(false);
    }
    let run_ids = runs.rows.iter().map(|run| run.id).collect::<Vec<_>>();
    for chunk in run_ids.chunks(RETENTION_BATCH_SIZE) {
        let remaining_checkpoints = tx
            .project::<AiRunCheckpointRetentionProjection>()
            .filter(AiRunCheckpointRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if !remaining_checkpoints.is_empty() {
            return Ok(false);
        }
        let remaining_adoptions = tx
            .query::<AiSubscriptionWaitAdoptionRecord>()
            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if !remaining_adoptions.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}
