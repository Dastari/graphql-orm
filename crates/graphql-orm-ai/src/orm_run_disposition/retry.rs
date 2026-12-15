//! Transactional retry-admission evaluation and queued retry-run creation.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_runs::{
    run_consequential_tool_dispatch_possible, run_produced_assistant_output,
    run_provider_dispatch_possible,
};
use crate::persistence::{AiMessageRecord, AiRunRecord, CreateAiRunRecordInput};
use crate::{
    AiRunRetryAdmission, AiRunRetryEvidence, AiRunState, AiRunTerminalEvent, classify_run_retry,
};

pub(super) struct RetryRunInsert<'a> {
    pub(super) run: &'a AiRunRecord,
    pub(super) terminal: AiRunTerminalEvent,
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) retry_run_id: Uuid,
    pub(super) input_message_id: Uuid,
    pub(super) principal_reference: serde_json::Value,
    pub(super) now_unix: i64,
    pub(super) filtering_excluded: bool,
}

pub(super) async fn admit_and_insert_retry_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    insert: RetryRunInsert<'_>,
) -> Result<Result<(), crate::AiRunRetryRefusal>, OrmPublicError> {
    let RetryRunInsert {
        run,
        terminal,
        session_id,
        run_id,
        retry_run_id,
        input_message_id,
        principal_reference,
        now_unix,
        filtering_excluded,
    } = insert;

    // Re-decide admission from committed rows inside the
    // same transaction that authors the new run.
    let evidence = AiRunRetryEvidence {
        terminal,
        produced_assistant_output: run_produced_assistant_output(tx, session_id, run_id).await?,
        provider_dispatch_possible: run_provider_dispatch_possible(tx, run, filtering_excluded)
            .await?,
        consequential_tool_dispatch_possible: run_consequential_tool_dispatch_possible(
            tx,
            run,
            terminal,
            filtering_excluded,
        )
        .await?,
    };
    let admission = classify_run_retry(evidence, run.error_code.as_deref());
    if admission != AiRunRetryAdmission::Allowed {
        return Ok(Err(crate::AiRunRetryRefusal::from_admission(admission)
            .expect("refusing admission has a reason")));
    }
    let message = tx
        .find_by_id::<AiMessageRecord>(&input_message_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    // Retry reuses the durable user message; it never
    // rewrites one, and it refuses a purged one because the
    // prompt no longer exists.
    if message.session_id != session_id
        || message.message_role != "user"
        || message.content_purged_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiRunRecord>(CreateAiRunRecordInput {
        effect_free_generation: None,
        recovery_epoch_id: None,
        execution_selection: run.execution_selection.clone(),
        id: retry_run_id,
        session_id,
        input_message_id,
        principal_reference,
        state: AiRunState::Queued.as_str().to_owned(),
        attempt_id: None,
        lease_owner: None,
        lease_generation: 0,
        lease_expires_at: None,
        lease_heartbeat_at: None,
        retry_count: 0,
        next_attempt_at: Some(now_unix),
        error_code: None,
        latest_checkpoint_id: None,
        cancellation_request_id: None,
        cancellation_requested_at: None,
        recovery_examined_at: 0,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(Ok(()))
}
