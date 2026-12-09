use std::collections::HashMap;

use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::limits::AiSessionRetentionLimits;
use super::super::support::{RETENTION_BATCH_SIZE, retention_query_page_size};
use super::super::validation::{session_scope, valid_policy, validate_session};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiContextCheckpointRecord, AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput,
    AiRunRecord, AiRunRecordWhereInput, AiSessionRecord,
};
use crate::{AiError, AiOrmBackend};

#[derive(Clone, Copy)]
pub(super) struct PruneLimits {
    pub(super) retention_query_page_size: i64,
    pub(super) event_limit: i64,
    pub(super) inbox_event_limit: i64,
    pub(super) context_checkpoint_limit: i64,
    pub(super) message_limit: i64,
    pub(super) proposal_limit: i64,
    pub(super) proposal_item_limit: i64,
    pub(super) tool_call_limit: i64,
    pub(super) approval_limit: i64,
    pub(super) attachment_limit: i64,
    pub(super) attachment_artifact_limit: i64,
    pub(super) run_limit: i64,
    pub(super) maximum_blocks: usize,
    pub(super) maximum_context_checkpoints: usize,
}

impl PruneLimits {
    pub(super) fn from_service(
        database: &Database<AiOrmBackend>,
        limits: &AiSessionRetentionLimits,
    ) -> Result<Self, AiError> {
        let retention_query_page_size = retention_query_page_size(database)?;
        let event_limit = i64::try_from(limits.maximum_live_delta_events_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid event limit".to_owned()))?;
        let inbox_event_limit = i64::try_from(limits.maximum_inbox_events_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid inbox event limit".to_owned()))?;
        let context_checkpoint_limit =
            i64::try_from(limits.maximum_context_checkpoints_per_session).map_err(|_| {
                AiError::InvalidConfiguration("invalid context checkpoint limit".to_owned())
            })?;
        let message_limit = i64::try_from(limits.maximum_messages_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid message limit".to_owned()))?;
        let proposal_limit = i64::try_from(limits.maximum_proposals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid proposal limit".to_owned()))?;
        let proposal_item_limit = i64::try_from(limits.maximum_proposal_items_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid proposal-item limit".to_owned()))?;
        let tool_call_limit = i64::try_from(limits.maximum_tool_calls_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid tool-call limit".to_owned()))?;
        let approval_limit = i64::try_from(limits.maximum_approvals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid approval limit".to_owned()))?;
        let attachment_limit = i64::try_from(limits.maximum_attachments_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid attachment limit".to_owned()))?;
        let attachment_artifact_limit =
            i64::try_from(limits.maximum_attachment_artifacts_per_session).map_err(|_| {
                AiError::InvalidConfiguration("invalid attachment-artifact limit".to_owned())
            })?;
        let run_limit = i64::try_from(limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        Ok(Self {
            retention_query_page_size,
            event_limit,
            inbox_event_limit,
            context_checkpoint_limit,
            message_limit,
            proposal_limit,
            proposal_item_limit,
            tool_call_limit,
            approval_limit,
            attachment_limit,
            attachment_artifact_limit,
            run_limit,
            maximum_blocks: limits.maximum_message_blocks_per_session,
            maximum_context_checkpoints: limits.maximum_context_checkpoints_per_session,
        })
    }
}

pub(super) struct SessionPruneTarget {
    pub(super) session: AiSessionRecord,
    pub(super) policy: AiRetentionPolicyRecord,
    pub(super) exact_scope_key: String,
    pub(super) deletion_cutoff_reached: bool,
}

pub(super) async fn load_session_prune_target(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    candidate: &AiSessionRecord,
    now: i64,
) -> Result<Option<SessionPruneTarget>, OrmPublicError> {
    let session = tx
        .find_by_id::<AiSessionRecord>(&candidate.id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if session.row_version != candidate.row_version {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    validate_session(&session)?;
    let scope = session_scope(&session);
    let exact_scope_key = crate::ai_scope_key(&scope);
    let policies = tx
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
        return Ok(None);
    };
    if !valid_policy(&policy, &scope, &exact_scope_key) {
        return Ok(None);
    }

    let deletion_cutoff_reached = if session.state == "deleting" {
        let deleted_at = session
            .deleted_at
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let cutoff = deleted_at
            .checked_add(policy.deleted_content_purge_seconds)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        cutoff <= now
    } else {
        false
    };

    Ok(Some(SessionPruneTarget {
        session,
        policy,
        exact_scope_key,
        deletion_cutoff_reached,
    }))
}

pub(super) async fn load_runs_by_id(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_ids: &[Uuid],
) -> Result<HashMap<Uuid, AiRunRecord>, OrmPublicError> {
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
    Ok(runs_by_id)
}

pub(super) fn validate_context_checkpoint_row(
    checkpoint: &AiContextCheckpointRecord,
    session: &AiSessionRecord,
) -> Result<(), OrmPublicError> {
    if checkpoint.id.is_nil()
        || checkpoint.session_id != session.id
        || checkpoint.through_sequence <= 0
        || checkpoint.through_sequence > session.message_head
        || checkpoint.source_hash.trim().is_empty()
        || checkpoint.source_hash.len() > 512
        || checkpoint.token_estimate < 0
        || checkpoint.provider_kind.trim().is_empty()
        || checkpoint.provider_model.trim().is_empty()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}
