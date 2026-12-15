use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use uuid::Uuid;

use super::super::service::OrmAiSessionRetentionService;
use super::cleanup::delete_session_metadata_rows;
use super::context::{FinalizeLimits, FinalizeTarget, load_finalize_target};
use super::dependencies::verify_content_dependencies_exhausted;
use super::records::{verify_messages_purged, verify_runs_closed};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiSessionRecord, AiSessionRecordWhereInput, CreateAiAuditEventRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{AiError, AiOrmBackend};

impl OrmAiSessionRetentionService {
    pub(in crate::orm_session_retention) async fn finalize_deleted_session(
        &self,
        session_id: Uuid,
        now: i64,
        filtering_excluded: bool,
    ) -> Result<bool, AiError> {
        if !filtering_excluded {
            return Ok(false);
        }
        let limits = FinalizeLimits::from_service(&self.database, &self.limits)?;
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let Some(target) = load_finalize_target(tx, session_id, now).await? else {
                        return Ok(false);
                    };
                    if !verify_content_dependencies_exhausted(tx, session_id).await? {
                        return Ok(false);
                    }
                    if !verify_messages_purged(tx, session_id, &target.session, &limits).await? {
                        return Ok(false);
                    }
                    if !verify_runs_closed(tx, &target.session, &limits).await? {
                        return Ok(false);
                    }
                    if !delete_session_metadata_rows(tx, session_id).await? {
                        return Ok(false);
                    }
                    commit_deleted_session(tx, session_id, &target, now).await
                })
            })
            .await;
        match result {
            Ok(finalized) => Ok(finalized),
            Err(error) if error.public_error().code == OrmErrorCode::Conflict => Ok(false),
            Err(error) => Err(map_transaction(error)),
        }
    }
}

async fn commit_deleted_session(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    target: &FinalizeTarget,
    now: i64,
) -> Result<bool, OrmPublicError> {
    if target.session.title.trim().is_empty() {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let outcome = tx
        .compare_and_swap::<AiSessionRecord>(
            &target.session.id,
            target.session.row_version,
            AiSessionRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some("deleting".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiSessionRecordInput {
                title: Some(String::new()),
                state: Some("deleted".to_owned()),
                last_activity_at: Some(now),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: "session-retention".to_owned(),
        action: "finalize_session_deletion".to_owned(),
        resource_kind: "ai_session".to_owned(),
        resource_reference: session_id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: "session_content_dependencies_exhausted".to_owned(),
        correlation_id: Uuid::new_v4().to_string(),
        causation_id: None,
        policy_version: Some(format!(
            "{}:{}",
            target.policy.id, target.policy.row_version
        )),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(true)
}
