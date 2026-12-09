//! Shared transaction queries and reconciliation outcome types for approval handoff.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

/// Resolved terminal state and audit/event identifiers for one wait reconciliation.
pub(super) struct ReconciledWaitOutcome {
    pub(super) final_state: AiRunState,
    pub(super) approval_id: Option<Uuid>,
    pub(super) tool_call_id: Option<Uuid>,
    pub(super) provider_response_id: Option<String>,
    pub(super) audit_outcome: &'static str,
}

/// Loads one run checkpoint row by primary key inside the active transaction.
pub(super) async fn load_checkpoint_by_id(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    checkpoint_id: Uuid,
) -> Result<Option<AiRunCheckpointRecord>, OrmPublicError> {
    tx.query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(checkpoint_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)
}

/// Loads one attempt outcome row by attempt ID inside the active transaction.
pub(super) async fn load_attempt_outcome_by_attempt_id(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    attempt_id: Uuid,
) -> Result<Option<AiRunAttemptOutcomeRecord>, OrmPublicError> {
    tx.query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            attempt_id: Some(UuidFilter {
                eq: Some(attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)
}
