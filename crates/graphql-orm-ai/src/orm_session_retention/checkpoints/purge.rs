use std::collections::HashMap;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{
    MutationLimit, OrderDirection, RetentionContext, RetentionPurgeOutcome,
};
use uuid::Uuid;

use super::super::service::OrmAiSessionRetentionService;
use super::super::support::{
    DeletingRunCheckpointPurgeOutcome, RETENTION_BATCH_SIZE, checkpoint_attempts,
};
use super::super::validation::checkpoint_fits_attempt;
use super::context::{DeletingCheckpointLimits, load_deleting_checkpoint_target};
use super::prerequisites::verify_session_content_purged;
use super::run_graph::verify_run_tool_graph;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
#[cfg(not(feature = "_mssql"))]
use crate::persistence::AiRunCheckpointRecord;
use crate::persistence::{
    AiAuditEventRecord, AiRetentionPolicyRecord, AiRunCheckpointRecordOrderField,
    AiRunCheckpointRecordWhereInput, AiRunCheckpointRetentionProjection,
    CreateAiAuditEventRecordInput,
};
use crate::{AiError, AiOrmBackend};

impl OrmAiSessionRetentionService {
    pub(in crate::orm_session_retention) async fn purge_run_checkpoints(
        &self,
        session_id: Uuid,
        now: i64,
        filtering_excluded: bool,
    ) -> Result<DeletingRunCheckpointPurgeOutcome, AiError> {
        if !filtering_excluded {
            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
        }
        let limits = DeletingCheckpointLimits::from_service(&self.database, &self.limits)?;
        self.database
            .retention_transaction(move |maintenance| {
                Box::pin(async move {
                    let Some(target) =
                        load_deleting_checkpoint_target(maintenance, session_id, now).await?
                    else {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    };
                    if !verify_session_content_purged(
                        maintenance,
                        session_id,
                        &target.session,
                        now,
                        &limits,
                    )
                    .await?
                    {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }
                    let Some(run_fences) = verify_run_tool_graph(
                        maintenance,
                        &target.session,
                        &limits,
                        filtering_excluded,
                    )
                    .await?
                    else {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    };
                    if run_fences.is_empty() {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Verified { deleted: 0 });
                    }
                    execute_deleting_checkpoint_purge(
                        maintenance,
                        session_id,
                        &target.policy,
                        &run_fences,
                        limits.checkpoint_limit,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }
}

async fn execute_deleting_checkpoint_purge(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    policy: &AiRetentionPolicyRecord,
    run_fences: &HashMap<Uuid, i64>,
    checkpoint_limit: i64,
) -> Result<DeletingRunCheckpointPurgeOutcome, OrmPublicError> {
    let run_ids = run_fences.keys().copied().collect::<Vec<_>>();
    let checkpoint_cap = usize::try_from(checkpoint_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut checkpoints = Vec::new();
    for chunk in run_ids.chunks(RETENTION_BATCH_SIZE) {
        let mut batch = maintenance
            .project::<AiRunCheckpointRetentionProjection>()
            .filter(AiRunCheckpointRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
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
            .internal_limit(checkpoint_limit)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        checkpoints.append(&mut batch);
    }
    if run_ids.len() > RETENTION_BATCH_SIZE {
        checkpoints.sort_by_key(|checkpoint| (checkpoint.created_at, checkpoint.id));
        checkpoints.truncate(checkpoint_cap);
    }
    let attempts = checkpoint_attempts!(maintenance, &checkpoints);
    let mut checkpoint_ids = Vec::with_capacity(checkpoints.len());
    for checkpoint in checkpoints {
        if checkpoint.id.is_nil()
            || !run_fences
                .get(&checkpoint.run_id)
                .is_some_and(|generation| {
                    checkpoint_fits_attempt(&checkpoint, *generation, &attempts)
                })
            || checkpoint.attempt_id.is_nil()
            || checkpoint.checkpoint_kind.trim().is_empty()
            || checkpoint.checkpoint_kind.len() > 128
            || checkpoint.checkpoint_hash.trim().is_empty()
            || checkpoint.checkpoint_hash.len() > 512
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        checkpoint_ids.push(checkpoint.id);
    }
    if checkpoint_ids.is_empty() {
        return Ok(DeletingRunCheckpointPurgeOutcome::Verified { deleted: 0 });
    }
    let mut total_affected = 0usize;
    for chunk in checkpoint_ids.chunks(RETENTION_BATCH_SIZE) {
        let maximum = u32::try_from(chunk.len())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let outcome = purge_checkpoint_rows(
            maintenance,
            AiRunCheckpointRecordWhereInput {
                id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            MutationLimit::new(maximum)?,
        )
        .await?;
        let RetentionPurgeOutcome::Purged { affected } = outcome else {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        };
        if affected != maximum {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        total_affected = total_affected
            .checked_add(
                usize::try_from(affected)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
            )
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    }
    maintenance
        .insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: "system".to_owned(),
            actor_subject: "session-retention".to_owned(),
            action: "purge_session_run_checkpoints".to_owned(),
            resource_kind: "ai_session".to_owned(),
            resource_reference: session_id.to_string(),
            outcome: "allowed".to_owned(),
            reason_code: "session_deletion_retention_expired".to_owned(),
            correlation_id: Uuid::new_v4().to_string(),
            causation_id: None,
            policy_version: Some(format!("{}:{}", policy.id, policy.row_version)),
        })
        .await
        .map_err(OrmPublicError::from)?;
    Ok(DeletingRunCheckpointPurgeOutcome::Verified {
        deleted: total_affected,
    })
}

pub(in crate::orm_session_retention) async fn purge_checkpoint_rows(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    filter: AiRunCheckpointRecordWhereInput,
    limit: MutationLimit,
) -> Result<RetentionPurgeOutcome, OrmPublicError> {
    #[cfg(not(feature = "_mssql"))]
    return maintenance
        .purge::<AiRunCheckpointRecord>(filter, limit)
        .await
        .map_err(OrmPublicError::from);
    #[cfg(feature = "_mssql")]
    {
        let _ = (maintenance, filter, limit);
        Err(OrmPublicError::with_message(
            OrmErrorCode::ServiceUnavailable,
            "SQL Server does not support append-only checkpoint purge",
        ))
    }
}
