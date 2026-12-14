use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{MutationLimit, RetentionContext, RetentionPurgeOutcome};
use uuid::Uuid;

use super::super::checkpoints::purge_checkpoint_rows;
use super::super::service::OrmAiSessionRetentionService;
use super::super::support::{RETENTION_BATCH_SIZE, RawCheckpointPurgeOutcome};
use super::context::{ExpiredCheckpointLimits, load_expired_checkpoint_target};
use super::selection::{
    CandidateSelection, has_expired_checkpoint_candidates_under_row_policy,
    select_expired_checkpoints,
};
use super::validation::validate_expired_checkpoints;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiRetentionPolicyRecord, AiRunCheckpointRecordWhereInput,
    AiRunCheckpointRetentionProjection, CreateAiAuditEventRecordInput,
};
use crate::{AiError, AiOrmBackend};

impl OrmAiSessionRetentionService {
    pub(in crate::orm_session_retention) async fn purge_expired_run_checkpoints(
        &self,
        session_id: Uuid,
        now: i64,
        filtering_excluded: bool,
    ) -> Result<RawCheckpointPurgeOutcome, AiError> {
        let limits = ExpiredCheckpointLimits::from_service(&self.database, &self.limits)?;
        let row_policy_registered = self.database.row_policy().is_some();
        self.database
            .retention_transaction(move |maintenance| {
                Box::pin(async move {
                    let Some(target) =
                        load_expired_checkpoint_target(maintenance, session_id, now).await?
                    else {
                        return Ok(RawCheckpointPurgeOutcome::NotApplicable);
                    };
                    if !filtering_excluded {
                        let has_work = if row_policy_registered {
                            has_expired_checkpoint_candidates_under_row_policy(
                                maintenance,
                                session_id,
                                target.raw_cutoff,
                                &limits,
                            )
                            .await?
                        } else {
                            !matches!(
                                select_expired_checkpoints(
                                    maintenance,
                                    session_id,
                                    target.raw_cutoff,
                                    &limits,
                                )
                                .await?,
                                CandidateSelection::Early(RawCheckpointPurgeOutcome::Noop)
                            )
                        };
                        return Ok(if has_work {
                            RawCheckpointPurgeOutcome::Blocked
                        } else {
                            RawCheckpointPurgeOutcome::Noop
                        });
                    }
                    let selected = match select_expired_checkpoints(
                        maintenance,
                        session_id,
                        target.raw_cutoff,
                        &limits,
                    )
                    .await?
                    {
                        CandidateSelection::Ready(selected) => selected,
                        CandidateSelection::Early(outcome) => return Ok(outcome),
                    };
                    if !validate_expired_checkpoints(
                        maintenance,
                        &target,
                        &selected,
                        &limits,
                        filtering_excluded,
                    )
                    .await?
                    {
                        return Ok(RawCheckpointPurgeOutcome::Blocked);
                    }
                    execute_expired_checkpoint_purge(
                        maintenance,
                        session_id,
                        &target.policy,
                        selected.eligible,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }
}

async fn execute_expired_checkpoint_purge(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    policy: &AiRetentionPolicyRecord,
    eligible: Vec<AiRunCheckpointRetentionProjection>,
) -> Result<RawCheckpointPurgeOutcome, OrmPublicError> {
    let checkpoint_ids = eligible
        .into_iter()
        .map(|checkpoint| checkpoint.id)
        .collect::<Vec<_>>();
    let mut total_affected = 0usize;
    for chunk in checkpoint_ids.chunks(RETENTION_BATCH_SIZE) {
        let maximum = u32::try_from(chunk.len())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let purge = purge_checkpoint_rows(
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
        let RetentionPurgeOutcome::Purged { affected } = purge else {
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
    Ok(RawCheckpointPurgeOutcome::Deleted(total_affected))
}
