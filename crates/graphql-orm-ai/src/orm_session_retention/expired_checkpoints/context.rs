use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::limits::AiSessionRetentionLimits;
use super::super::support::retention_query_page_size;
use super::super::validation::{session_scope, valid_policy, validate_session};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput, AiSessionRecord,
    AiSessionRecordWhereInput,
};
use crate::{AiError, AiOrmBackend};

#[derive(Clone, Copy)]
pub(super) struct ExpiredCheckpointLimits {
    pub(super) retention_query_page_size: i64,
    pub(super) run_limit: i64,
    pub(super) tool_call_limit: i64,
    pub(super) approval_limit: i64,
    pub(super) checkpoint_limit: i64,
    pub(super) checkpoint_scan_limit: i64,
}

impl ExpiredCheckpointLimits {
    pub(super) fn from_service(
        database: &Database<AiOrmBackend>,
        limits: &AiSessionRetentionLimits,
    ) -> Result<Self, AiError> {
        let retention_query_page_size = retention_query_page_size(database)?;
        let run_limit = i64::try_from(limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        let tool_call_limit = i64::try_from(limits.maximum_tool_calls_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid tool-call limit".to_owned()))?;
        let approval_limit = i64::try_from(limits.maximum_approvals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid approval limit".to_owned()))?;
        let checkpoint_limit =
            i64::try_from(limits.maximum_run_checkpoints_per_session).map_err(|_| {
                AiError::InvalidConfiguration("invalid run checkpoint limit".to_owned())
            })?;
        let checkpoint_scan_limit = checkpoint_limit.checked_add(run_limit).ok_or_else(|| {
            AiError::InvalidConfiguration("invalid run checkpoint scan limit".to_owned())
        })?;
        Ok(Self {
            retention_query_page_size,
            run_limit,
            tool_call_limit,
            approval_limit,
            checkpoint_limit,
            checkpoint_scan_limit,
        })
    }
}

pub(super) struct ExpiredCheckpointTarget {
    pub(super) session_id: Uuid,
    pub(super) session: AiSessionRecord,
    pub(super) policy: AiRetentionPolicyRecord,
    pub(super) raw_cutoff: i64,
}

pub(super) async fn load_expired_checkpoint_target(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    now: i64,
) -> Result<Option<ExpiredCheckpointTarget>, OrmPublicError> {
    let mut sessions = maintenance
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
    let session = sessions.remove(0);
    validate_session(&session)?;
    let scope = session_scope(&session);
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
        return Ok(None);
    };
    if !valid_policy(&policy, &scope, &exact_scope_key) {
        return Ok(None);
    }
    if session.state == "deleting" {
        let deleted_at = session
            .deleted_at
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let deletion_cutoff = deleted_at
            .checked_add(policy.deleted_content_purge_seconds)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if deletion_cutoff <= now {
            return Ok(None);
        }
    }
    let raw_cutoff = now
        .checked_sub(policy.raw_payload_retention_seconds)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    Ok(Some(ExpiredCheckpointTarget {
        session_id,
        session,
        policy,
        raw_cutoff,
    }))
}
