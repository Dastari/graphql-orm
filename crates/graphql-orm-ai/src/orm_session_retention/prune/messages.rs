use std::collections::HashSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use super::super::provider_session::retire_purged_provider_session;
use super::super::support::{bounded_retention_rows, delete_ids_exact};
use super::super::validation::{run_state_is_retention_closed, validate_message};
use super::context::{
    PruneLimits, SessionPruneTarget, load_runs_by_id, validate_context_checkpoint_row,
};
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiContextCheckpointRecord,
    AiContextCheckpointRecordWhereInput, AiMessageBlockRecord, AiMessageBlockRecordWhereInput,
    AiMessageRecord, AiMessageRecordWhereInput, AiSessionRecord, UpdateAiMessageRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

#[derive(Default)]
pub(super) struct MessagePurgeOutcome {
    pub(super) messages_purged: usize,
    pub(super) blocks_deleted: usize,
    pub(super) messages_blocked: usize,
    pub(super) context_checkpoints_invalidated: usize,
}

pub(super) async fn purge_session_messages(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    target: &SessionPruneTarget,
    limits: &PruneLimits,
    now: i64,
    message_cutoff: i64,
    filtering_excluded: bool,
) -> Result<MessagePurgeOutcome, OrmPublicError> {
    let mut outcome = MessagePurgeOutcome::default();
    let session = &target.session;
    let deletion_cutoff_reached = target.deletion_cutoff_reached;

    let messages = tx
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
        .default_order()
        .internal_limit(limits.message_limit)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    // Never purge messages on an active, archived, or pre-cutoff deleting
    // session while row filtering cannot be excluded: a hidden context
    // checkpoint, provider-session binding, or linked attachment could stay
    // behind after the message is tombstoned (#1593).
    if !deletion_cutoff_reached && !filtering_excluded {
        let mut previous_message_sequence = None;
        for message in messages {
            validate_message(&message, session, previous_message_sequence)?;
            previous_message_sequence = Some(message.sequence);
            let Some(finalized_at) = message.finalized_at else {
                outcome.messages_blocked += 1;
                continue;
            };
            if finalized_at <= message_cutoff {
                outcome.messages_blocked += 1;
            }
        }
        return Ok(outcome);
    }
    // A retained provider-side thread holds every message at or below its
    // watermark. Purging such a message must also retire that thread, or the
    // provider keeps the purged content in context until the binding expires.
    // A thread in use by a run is left alone and the purge waits.
    let bindings = tx
        .query::<AiProviderSessionBindingRecord>()
        .filter(AiProviderSessionBindingRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let retained_binding = match bindings.as_slice() {
        [] => None,
        [binding] => Some(binding.clone()),
        _ => return Err(OrmPublicError::new(OrmErrorCode::InternalError)),
    };
    let message_run_ids = messages
        .iter()
        .filter_map(|message| message.run_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let message_runs_by_id = load_runs_by_id(tx, &message_run_ids).await?;
    let mut cached_context_checkpoints: Option<Result<Vec<AiContextCheckpointRecord>, ()>> = None;
    let mut invalidated_checkpoint_ids = Vec::new();
    let mut block_ids_to_delete = Vec::new();
    let mut retained_content_purged = false;
    let mut previous_message_sequence = None;
    for message in messages {
        validate_message(&message, session, previous_message_sequence)?;
        previous_message_sequence = Some(message.sequence);
        let Some(finalized_at) = message.finalized_at else {
            outcome.messages_blocked += 1;
            continue;
        };
        if !deletion_cutoff_reached && finalized_at > message_cutoff {
            continue;
        }
        let Some(run_id) = message.run_id else {
            outcome.messages_blocked += 1;
            continue;
        };
        let Some(run) = message_runs_by_id.get(&run_id) else {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        };
        let run_state = AiRunState::from_persisted(&run.state)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if run.session_id != session.id || !run_state_is_retention_closed(run_state) {
            outcome.messages_blocked += 1;
            continue;
        }
        let attachments = tx
            .query::<AiAttachmentRecord>()
            .filter(AiAttachmentRecordWhereInput {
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
        if !attachments.is_empty() {
            outcome.messages_blocked += 1;
            continue;
        }
        let expected_blocks = usize::try_from(message.block_count)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if expected_blocks > limits.maximum_blocks.saturating_sub(outcome.blocks_deleted) {
            outcome.messages_blocked += 1;
            continue;
        }
        let mut blocks = bounded_retention_rows!(
            tx,
            AiMessageBlockRecord,
            AiMessageBlockRecordWhereInput {
                message_id: Some(UuidFilter {
                    eq: Some(message.id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            expected_blocks,
            limits.retention_query_page_size
        );
        blocks
            .rows
            .sort_by_key(|block| (block.block_index, block.id));
        if blocks.overflowed
            || blocks.rows.len() != expected_blocks
            || blocks.rows.iter().enumerate().any(|(index, block)| {
                block.message_id != message.id
                    || i64::try_from(index).ok() != Some(block.block_index)
            })
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        if let Some(binding) = retained_binding.as_ref()
            && message.sequence <= binding.through_message_sequence
        {
            match binding.state.as_str() {
                "active" => retained_content_purged = true,
                "claimed" | "parked_wait" => {
                    outcome.messages_blocked += 1;
                    continue;
                }
                _ => {}
            }
        }
        if cached_context_checkpoints.is_none() {
            cached_context_checkpoints = Some(load_context_checkpoints(tx, session, limits).await?);
        }
        match cached_context_checkpoints.as_mut() {
            Some(Err(())) => {
                outcome.messages_blocked += 1;
                continue;
            }
            Some(Ok(remaining_checkpoints)) => {
                let mut kept = Vec::with_capacity(remaining_checkpoints.len());
                for checkpoint in remaining_checkpoints.drain(..) {
                    if checkpoint.through_sequence >= message.sequence {
                        invalidated_checkpoint_ids.push(checkpoint.id);
                        outcome.context_checkpoints_invalidated += 1;
                    } else {
                        kept.push(checkpoint);
                    }
                }
                *remaining_checkpoints = kept;
            }
            None => unreachable!(),
        }
        let updated = tx
            .compare_and_swap::<AiMessageRecord>(
                &message.id,
                message.row_version,
                AiMessageRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(session.id),
                        ..Default::default()
                    }),
                    content_purged_at: Some(IntFilter {
                        is_null: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiMessageRecordInput {
                    protected_preview: Some(None),
                    block_count: Some(0),
                    content_purged_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        for block in blocks.rows {
            block_ids_to_delete.push(block.id);
            outcome.blocks_deleted += 1;
        }
        outcome.messages_purged += 1;
    }
    if !deletion_cutoff_reached && filtering_excluded {
        collect_leftover_context_checkpoints_for_purged_messages(
            tx,
            session,
            limits,
            &mut cached_context_checkpoints,
            &mut invalidated_checkpoint_ids,
            &mut outcome,
        )
        .await?;
    }
    delete_ids_exact::<AiContextCheckpointRecord>(tx, &invalidated_checkpoint_ids).await?;
    delete_ids_exact::<AiMessageBlockRecord>(tx, &block_ids_to_delete).await?;
    if retained_content_purged && let Some(binding) = retained_binding.as_ref() {
        retire_purged_provider_session(tx, binding, now).await?;
    }
    Ok(outcome)
}

/// Repairs active, archived, or pre-cutoff deleting sessions on an unfiltered
/// handle when an earlier filtered pass purged a message while a covering
/// context-checkpoint summary stayed behind (#1593).
pub(super) async fn reconcile_purged_message_context_checkpoints(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &PruneLimits,
) -> Result<MessagePurgeOutcome, OrmPublicError> {
    let mut outcome = MessagePurgeOutcome::default();
    let mut cached_context_checkpoints = None;
    let mut invalidated_checkpoint_ids = Vec::new();
    collect_leftover_context_checkpoints_for_purged_messages(
        tx,
        session,
        limits,
        &mut cached_context_checkpoints,
        &mut invalidated_checkpoint_ids,
        &mut outcome,
    )
    .await?;
    delete_ids_exact::<AiContextCheckpointRecord>(tx, &invalidated_checkpoint_ids).await?;
    Ok(outcome)
}

async fn load_context_checkpoints(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &PruneLimits,
) -> Result<Result<Vec<AiContextCheckpointRecord>, ()>, OrmPublicError> {
    let checkpoints = bounded_retention_rows!(
        tx,
        AiContextCheckpointRecord,
        AiContextCheckpointRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        },
        limits.maximum_context_checkpoints,
        limits.retention_query_page_size
    );
    if checkpoints.overflowed {
        Ok(Err(()))
    } else {
        for checkpoint in &checkpoints.rows {
            validate_context_checkpoint_row(checkpoint, session)?;
        }
        Ok(Ok(checkpoints.rows))
    }
}

async fn collect_leftover_context_checkpoints_for_purged_messages(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &PruneLimits,
    cached_context_checkpoints: &mut Option<Result<Vec<AiContextCheckpointRecord>, ()>>,
    invalidated_checkpoint_ids: &mut Vec<uuid::Uuid>,
    outcome: &mut MessagePurgeOutcome,
) -> Result<(), OrmPublicError> {
    let Some(earliest_purged) = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            content_purged_at: Some(IntFilter {
                is_null: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    if earliest_purged.session_id != session.id
        || earliest_purged.sequence <= 0
        || earliest_purged.sequence > session.message_head
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(Ok(remaining_checkpoints)) = cached_context_checkpoints.as_mut() {
        let mut kept = Vec::with_capacity(remaining_checkpoints.len());
        for checkpoint in remaining_checkpoints.drain(..) {
            if checkpoint.through_sequence >= earliest_purged.sequence {
                invalidated_checkpoint_ids.push(checkpoint.id);
                outcome.context_checkpoints_invalidated += 1;
            } else {
                kept.push(checkpoint);
            }
        }
        *remaining_checkpoints = kept;
        return Ok(());
    }

    // Inspect only checkpoints at or above `earliest_purged.sequence` by
    // reading in `default_order()` (`through_sequence DESC`, unique per session). When the
    // highest checkpoint is strictly below `earliest_purged.sequence`, nothing
    // covers a purged message and we return after a single bounded read without
    // touching `messages_blocked` or loading non-covering checkpoints.
    let remaining_budget = limits
        .maximum_context_checkpoints
        .saturating_sub(invalidated_checkpoint_ids.len());
    if remaining_budget == 0 {
        return Ok(());
    }
    let Some(latest_checkpoint) = tx
        .query::<AiContextCheckpointRecord>()
        .filter(AiContextCheckpointRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    validate_context_checkpoint_row(&latest_checkpoint, session)?;
    if latest_checkpoint.through_sequence < earliest_purged.sequence {
        return Ok(());
    }

    let mut already_invalidated = invalidated_checkpoint_ids
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    let mut collected = 0usize;
    if already_invalidated.insert(latest_checkpoint.id) {
        invalidated_checkpoint_ids.push(latest_checkpoint.id);
        outcome.context_checkpoints_invalidated += 1;
        collected += 1;
    }
    let page_size = usize::try_from(limits.retention_query_page_size)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if page_size == 0 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let mut offset = 1i64;
    while collected < remaining_budget {
        let requested = (remaining_budget - collected).min(page_size);
        let requested_i64 = i64::try_from(requested)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let page = tx
            .query::<AiContextCheckpointRecord>()
            .filter(AiContextCheckpointRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .offset(offset)
            .internal_limit(requested_i64)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        let page_len = page.len();
        let mut reached_below_threshold = false;
        for checkpoint in page {
            validate_context_checkpoint_row(&checkpoint, session)?;
            if checkpoint.through_sequence < earliest_purged.sequence {
                reached_below_threshold = true;
                break;
            }
            if already_invalidated.insert(checkpoint.id) {
                invalidated_checkpoint_ids.push(checkpoint.id);
                outcome.context_checkpoints_invalidated += 1;
                collected += 1;
                if collected >= remaining_budget {
                    break;
                }
            }
        }
        if reached_below_threshold || page_len < requested {
            break;
        }
        offset = offset
            .checked_add(
                i64::try_from(page_len)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
            )
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    }
    Ok(())
}
