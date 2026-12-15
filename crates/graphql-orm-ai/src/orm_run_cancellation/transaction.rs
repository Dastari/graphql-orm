//! Transactional state transition for owner-authorized durable run cancellation.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::dependents::{
    MissingLinkedRow, append_cancelled_attempt_outcome, cancel_active_tool_calls,
    cancel_background_submission, cancel_subscription_wait,
};
use crate::AiOrmBackend;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAuditEventRecord, AiRunCancellationRequestRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunRecordWhereInput, AiSessionEventRecord,
    AiSessionRecord, AiSessionRecordWhereInput, CreateAiAuditEventRecordInput,
    CreateAiRunCancellationRequestRecordInput, CreateAiSessionEventRecordInput,
    UpdateAiRunRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiRunCancellationView, AiRunState, AiRunTerminalEvent, AiScope, AiSessionWakeup};

#[derive(Clone)]
pub(super) struct PreparedCancellation {
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) client_request_id: Uuid,
    pub(super) principal_kind: String,
    pub(super) principal_subject: String,
    pub(super) scope: AiScope,
    pub(super) request_event_id: Uuid,
    pub(super) final_event_id: Uuid,
    pub(super) request_inbox_event_id: Uuid,
    pub(super) final_inbox_event_id: Uuid,
    pub(super) request_payload: serde_json::Value,
    pub(super) final_payload: serde_json::Value,
    pub(super) request_inbox_payload: serde_json::Value,
    pub(super) final_inbox_payload: serde_json::Value,
    pub(super) now_unix: i64,
    pub(super) maximum_active_tool_calls: usize,
    pub(super) filtering_excluded: bool,
}

pub(super) async fn commit_cancellation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    prepared: PreparedCancellation,
) -> Result<(AiRunCancellationView, Vec<MissingLinkedRow>), OrmPublicError> {
    let PreparedCancellation {
        session_id,
        run_id,
        client_request_id,
        principal_kind,
        principal_subject,
        scope,
        request_event_id,
        final_event_id,
        request_inbox_event_id,
        final_inbox_event_id,
        request_payload,
        final_payload,
        request_inbox_payload,
        final_inbox_payload,
        now_unix,
        maximum_active_tool_calls,
        filtering_excluded,
    } = prepared;

    if let Some(existing) = crate::orm_support::heap_future(|| {
        tx.find_by_id::<AiRunCancellationRequestRecord>(&client_request_id)
    })
    .await
    .map_err(OrmPublicError::from)?
    {
        if existing.session_id != session_id
            || existing.run_id != run_id
            || existing.principal_kind != principal_kind
            || existing.principal_subject != principal_subject
            || existing.outcome_state != AiRunState::Cancelled.as_str()
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        let run = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunRecord>(&run_id))
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        if run.session_id != session_id
            || run.state != AiRunState::Cancelled.as_str()
            || run.cancellation_request_id != Some(client_request_id)
            || run.cancellation_requested_at != Some(existing.requested_at)
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        return Ok((
            AiRunCancellationView {
                session_id,
                run_id,
                client_request_id,
                state: existing.outcome_state,
                requested_at: existing.requested_at,
            },
            Vec::new(),
        ));
    }

    let session = crate::orm_support::heap_future(|| tx.find_by_id::<AiSessionRecord>(&session_id))
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if session.owner_principal_kind != principal_kind
        || session.owner_subject != principal_subject
        || session.deleted_at.is_some()
        || !matches!(session.state.as_str(), "active" | "archived")
    {
        return Err(OrmPublicError::not_found());
    }
    let run = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunRecord>(&run_id))
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let state = AiRunState::from_persisted(&run.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if run.session_id != session_id
        || state.is_terminal()
        || run.cancellation_request_id.is_some()
        || run.cancellation_requested_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    // A run that stored its answer is closing as completed. The run row
    // records the answer in the transaction that stores it, and both that
    // transaction and this one update the run under its row version, so a
    // handle that hides the answer's message and checkpoint rows cannot cancel
    // it either.
    if run.assistant_output_generation.is_some() {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let mut missing_rows = Vec::new();
    if let Some(checkpoint_id) = run.latest_checkpoint_id {
        if let Some(checkpoint) = crate::orm_support::heap_future(|| {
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
        })
        .await
        .map_err(OrmPublicError::from)?
        {
            if checkpoint.run_id != run.id
                || checkpoint.checkpoint_kind == "assistant_output_persisted"
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        } else {
            if crate::orm_runs::run_produced_assistant_output(tx, &run).await? {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            missing_rows.push(MissingLinkedRow {
                resource_kind: "ai_run_checkpoint",
                resource_reference: checkpoint_id,
                reason_code: "owner_cancelled_checkpoint_missing",
            });
        }
    }

    crate::orm_support::heap_future(|| {
        cancel_active_tool_calls(
            tx,
            &run,
            state,
            maximum_active_tool_calls,
            now_unix,
            &mut missing_rows,
        )
    })
    .await?;
    cancel_background_submission(tx, &run, now_unix).await?;
    cancel_subscription_wait(tx, &run).await?;

    let request_sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
    let final_sequence = request_sequence
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
    if !matches!(
        crate::orm_support::heap_future(|| tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                stream_head: Some(final_sequence),
                last_activity_at: Some(now_unix),
                ..Default::default()
            },
        ))
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    // The run row records the start of every consequential call in the
    // transaction that starts it, and that transaction and this one both
    // update the run under its row version. So evidence that covers the
    // current lease generation proves that no such call started and none can
    // start after this commit, and neither a missing call row nor a handle
    // that may hide one changes the answer.
    let proven_effect_free =
        run.lease_generation > 0 && run.effect_free_generation == Some(run.lease_generation);
    let effect_uncertain = !proven_effect_free
        && (missing_rows
            .iter()
            .any(|row| row.reason_code == "owner_cancelled_tool_call_missing")
            || (run.lease_generation > 0 && !filtering_excluded));
    let run_error_code = if effect_uncertain {
        crate::orm_runs::OWNER_CANCELLED_EFFECT_UNCERTAIN_CODE
    } else {
        "owner_cancelled"
    };
    if !matches!(
        crate::orm_support::heap_future(|| tx.compare_and_swap::<AiRunRecord>(
            &run.id,
            run.row_version,
            AiRunRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(run.state.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiRunRecordInput {
                state: Some(AiRunState::Cancelled.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(run_error_code.to_owned())),
                cancellation_request_id: Some(Some(client_request_id)),
                cancellation_requested_at: Some(Some(now_unix)),
                ..Default::default()
            },
        ))
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }

    append_cancelled_attempt_outcome(tx, &run, now_unix, &mut missing_rows).await?;
    crate::orm_support::heap_future(|| {
        tx.insert::<AiRunCancellationRequestRecord>(CreateAiRunCancellationRequestRecordInput {
            id: client_request_id,
            session_id,
            run_id,
            principal_kind: principal_kind.clone(),
            principal_subject: principal_subject.clone(),
            outcome_state: AiRunState::Cancelled.as_str().to_owned(),
            requested_at: now_unix,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    crate::orm_support::heap_future(|| {
        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
            id: request_event_id,
            session_id,
            sequence: request_sequence,
            event_type: "run_cancellation_requested".to_owned(),
            run_id: Some(run_id),
            causation_id: Some(client_request_id.to_string()),
            correlation_id: client_request_id.to_string(),
            protected_payload: request_payload,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    crate::orm_support::heap_future(|| {
        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
            id: final_event_id,
            session_id,
            sequence: final_sequence,
            event_type: AiRunTerminalEvent::Cancelled.event_type().to_owned(),
            run_id: Some(run_id),
            causation_id: Some(request_event_id.to_string()),
            correlation_id: client_request_id.to_string(),
            protected_payload: final_payload,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiSessionWakeup {
        session_id,
        sequence: request_sequence,
    });
    tx.queue_event(AiSessionWakeup {
        session_id,
        sequence: final_sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: request_inbox_event_id,
            principal_kind: principal_kind.clone(),
            principal_subject: principal_subject.clone(),
            scope: scope.clone(),
            session_id,
            event_type: "run_cancellation_requested".to_owned(),
            protected_payload: request_inbox_payload,
            created_at: now_unix,
        },
    )
    .await?;
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: final_inbox_event_id,
            principal_kind: principal_kind.clone(),
            principal_subject: principal_subject.clone(),
            scope,
            session_id,
            event_type: AiRunTerminalEvent::Cancelled.event_type().to_owned(),
            protected_payload: final_inbox_payload,
            created_at: now_unix,
        },
    )
    .await?;
    crate::orm_support::heap_future(|| {
        crate::orm_session_triage::on_run_terminal(
            tx,
            &session,
            run.id,
            AiRunState::Cancelled,
            now_unix,
        )
    })
    .await?;
    crate::orm_support::heap_future(|| {
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: principal_kind.clone(),
            actor_subject: principal_subject.clone(),
            action: "ai.run.cancel".to_owned(),
            resource_kind: "ai_run".to_owned(),
            resource_reference: run_id.to_string(),
            outcome: "cancelled".to_owned(),
            reason_code: "owner_cancelled".to_owned(),
            correlation_id: client_request_id.to_string(),
            causation_id: None,
            policy_version: None,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    for missing in &missing_rows {
        crate::orm_support::heap_future(|| {
            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                actor_principal_kind: principal_kind.clone(),
                actor_subject: principal_subject.clone(),
                action: "ai.run.cancel.linked_row_missing".to_owned(),
                resource_kind: missing.resource_kind.to_owned(),
                resource_reference: missing.resource_reference.to_string(),
                outcome: "skipped".to_owned(),
                reason_code: missing.reason_code.to_owned(),
                correlation_id: client_request_id.to_string(),
                causation_id: Some(run_id.to_string()),
                policy_version: None,
            })
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    Ok((
        AiRunCancellationView {
            session_id,
            run_id,
            client_request_id,
            state: AiRunState::Cancelled.as_str().to_owned(),
            requested_at: now_unix,
        },
        missing_rows,
    ))
}
