use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::limits::AiSessionRetentionLimits;
use super::super::support::retention_query_page_size;
use super::super::validation::{session_scope, valid_policy, validate_session};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput, AiSessionRecord,
};
use crate::{AiError, AiOrmBackend};

#[derive(Clone, Copy)]
pub(super) struct FinalizeLimits {
    pub(super) retention_query_page_size: i64,
    pub(super) run_limit: i64,
    pub(super) message_limit: i64,
}

impl FinalizeLimits {
    pub(super) fn from_service(
        database: &Database<AiOrmBackend>,
        limits: &AiSessionRetentionLimits,
    ) -> Result<Self, AiError> {
        let retention_query_page_size = retention_query_page_size(database)?;
        let run_limit = i64::try_from(limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        let message_limit = i64::try_from(limits.maximum_messages_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid message limit".to_owned()))?;
        Ok(Self {
            retention_query_page_size,
            run_limit,
            message_limit,
        })
    }
}

pub(super) struct FinalizeTarget {
    pub(super) session: AiSessionRecord,
    pub(super) policy: AiRetentionPolicyRecord,
}

pub(super) async fn load_finalize_target(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    now: i64,
) -> Result<Option<FinalizeTarget>, OrmPublicError> {
    let session = tx
        .find_by_id::<AiSessionRecord>(&session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    validate_session(&session)?;
    if session.state != "deleting" {
        return Ok(None);
    }
    let deleted_at = session
        .deleted_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let scope = session_scope(&session);
    let exact_scope_key = crate::ai_scope_key(&scope);
    let mut policies = tx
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
    if policies.len() != 1 {
        return Ok(None);
    }
    let policy = policies.remove(0);
    if !valid_policy(&policy, &scope, &exact_scope_key)
        || deleted_at
            .checked_add(policy.deleted_content_purge_seconds)
            .is_none_or(|cutoff| cutoff > now)
    {
        return Ok(None);
    }
    Ok(Some(FinalizeTarget { session, policy }))
}
