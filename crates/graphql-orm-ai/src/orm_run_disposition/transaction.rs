//! Transactional state transition for owner-authorized failed-run disposition.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::retry::{RetryRunInsert, admit_and_insert_retry_run};
use crate::AiOrmBackend;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiRunFailureDispositionRecord, AiRunFailureDispositionRecordWhereInput, AiRunRecord,
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiRunFailureDispositionRecordInput, CreateAiSessionEventRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{AiRunDisposition, AiRunTerminalEvent, AiScope, AiSessionWakeup};

#[derive(Clone)]
pub(super) struct PreparedDisposition {
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) client_request_id: Uuid,
    pub(super) disposition: AiRunDisposition,
    pub(super) terminal: AiRunTerminalEvent,
    pub(super) retry_run_id: Option<Uuid>,
    pub(super) input_message_id: Uuid,
    pub(super) expected_run: AiRunRecord,
    pub(super) source_state: String,
    pub(super) source_outcome_code: Option<String>,
    pub(super) owner_kind: String,
    pub(super) owner_subject: String,
    pub(super) principal_reference: serde_json::Value,
    pub(super) event_id: Uuid,
    pub(super) inbox_event_id: Uuid,
    pub(super) event_type: &'static str,
    pub(super) protected_event: serde_json::Value,
    pub(super) protected_inbox_event: serde_json::Value,
    pub(super) now_unix: i64,
    pub(super) filtering_excluded: bool,
}

pub(super) async fn commit_disposition(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    prepared: PreparedDisposition,
) -> Result<Result<AiRunFailureDispositionRecord, crate::AiRunRetryRefusal>, OrmPublicError> {
    let PreparedDisposition {
        session_id,
        run_id,
        client_request_id,
        disposition,
        terminal,
        retry_run_id,
        input_message_id,
        expected_run,
        source_state,
        source_outcome_code,
        owner_kind,
        owner_subject,
        principal_reference,
        event_id,
        inbox_event_id,
        event_type,
        protected_event,
        protected_inbox_event,
        now_unix,
        filtering_excluded,
    } = prepared;

    let session = tx
        .find_by_id::<AiSessionRecord>(&session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if !matches!(session.state.as_str(), "active") || session.deleted_at.is_some() {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let run = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    // The run must not have changed between admission and the
    // commit; a terminal run should be immutable, and anything
    // else means the decision was made against stale evidence.
    if run != expected_run {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    // At most one disposition wins per source run.
    let existing = tx
        .query::<AiRunFailureDispositionRecord>()
        .filter(AiRunFailureDispositionRecordWhereInput {
            source_run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if !existing.is_empty() {
        // No writes precede this refusal. Carry the closed reason
        // through a successful read-only transaction; commit failures
        // still use the ordinary persistence error path.
        return Ok(Err(crate::AiRunRetryRefusal::AlreadyDisposed));
    }

    if let Some(retry_run_id) = retry_run_id
        && let Err(refusal) = admit_and_insert_retry_run(
            tx,
            RetryRunInsert {
                run: &run,
                terminal,
                session_id,
                run_id,
                retry_run_id,
                input_message_id,
                principal_reference,
                now_unix,
                filtering_excluded,
            },
        )
        .await?
    {
        return Ok(Err(refusal));
    }

    let sequence = session
        .stream_head
        .checked_add(1)
        .filter(|sequence| *sequence <= i64::from(i32::MAX))
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
    if !matches!(
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                stream_head: Some(sequence),
                last_activity_at: Some(now_unix),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }

    let record = tx
        .insert::<AiRunFailureDispositionRecord>(CreateAiRunFailureDispositionRecordInput {
            id: client_request_id,
            session_id,
            source_run_id: run_id,
            input_message_id,
            disposition: disposition.as_str().to_owned(),
            retry_run_id,
            source_state,
            source_outcome_code,
            principal_kind: owner_kind.clone(),
            principal_subject: owner_subject.clone(),
            decided_at: now_unix,
        })
        .await
        .map_err(OrmPublicError::from)?;
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: event_id,
        session_id,
        sequence,
        event_type: event_type.to_owned(),
        run_id: Some(run_id),
        causation_id: Some(client_request_id.to_string()),
        correlation_id: client_request_id.to_string(),
        protected_payload: protected_event,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiSessionWakeup {
        session_id,
        sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: inbox_event_id,
            principal_kind: owner_kind,
            principal_subject: owner_subject,
            scope: AiScope {
                kind: session.scope_kind.clone(),
                id: session.scope_id.clone(),
                tenant_id: session.tenant_id.clone(),
            },
            session_id,
            event_type: event_type.to_owned(),
            protected_payload: protected_inbox_event,
            created_at: now_unix,
        },
    )
    .await?;
    if disposition == AiRunDisposition::Retried {
        crate::orm_support::heap_future(|| {
            crate::orm_session_triage::on_user_input_queued(tx, &session, now_unix)
        })
        .await?;
    }
    Ok(Ok(record))
}
