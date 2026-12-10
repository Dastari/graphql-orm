//! Active-run status inspection shared by triage mutations and terminal-run hooks.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::AiRunState;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::heap_future;
use crate::persistence::{AiRunRecord, AiRunRecordWhereInput};

pub(in crate::orm_session_triage) enum SessionActiveRunStatus {
    Idle,
    Working,
    PendingAttention,
}

pub(in crate::orm_session_triage) async fn session_active_run_status(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    excluding_run_id: Option<Uuid>,
) -> Result<SessionActiveRunStatus, OrmPublicError> {
    let active_states = vec![
        AiRunState::Queued.as_str().to_owned(),
        AiRunState::Leased.as_str().to_owned(),
        AiRunState::Running.as_str().to_owned(),
        AiRunState::WaitingApproval.as_str().to_owned(),
        AiRunState::WaitingTool.as_str().to_owned(),
        AiRunState::WaitingReauth.as_str().to_owned(),
        AiRunState::WaitingProvider.as_str().to_owned(),
        AiRunState::WaitingSubscription.as_str().to_owned(),
        AiRunState::RetryScheduled.as_str().to_owned(),
    ];
    let runs = heap_future(|| {
        tx.query::<AiRunRecord>()
            .filter(AiRunRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    in_list: Some(active_states),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .internal_limit(101)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    let mut working = false;
    for run in runs {
        if excluding_run_id == Some(run.id) {
            continue;
        }
        if matches!(
            AiRunState::from_persisted(&run.state),
            Some(AiRunState::WaitingApproval | AiRunState::WaitingReauth)
        ) {
            return Ok(SessionActiveRunStatus::PendingAttention);
        }
        working = true;
    }
    if working {
        Ok(SessionActiveRunStatus::Working)
    } else {
        Ok(SessionActiveRunStatus::Idle)
    }
}
