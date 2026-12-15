//! Terminal run events and immutable attempt outcomes.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;
use uuid::Uuid;

use super::metadata::terminal_event_metadata;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::{
    AiRunLease, MissingToolStepPolicy, abandon_native_approval_candidates,
    close_open_tool_calls_of_run, close_run_dependents, run_consequential_tool_dispatch_possible,
    run_produced_assistant_output, run_provider_dispatch_possible,
};
use crate::persistence::{
    AiRunAttemptOutcomeRecord, AiRunRecord, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiRunAttemptOutcomeRecordInput,
    CreateAiSessionEventRecordInput, UpdateAiSessionRecordInput,
};
use crate::{
    AiOrmBackend, AiRunFailure, AiRunRetryEvidence, AiRunState, AiRunTerminalEvent, AiScope,
    AiSessionWakeup, classify_run_retry,
};

/// Whether a session in this state still takes the terminal event of a run. A
/// session that is being deleted does, so that retention can purge it.
pub(crate) fn session_accepts_terminal_event(session: &AiSessionRecord) -> bool {
    match session.state.as_str() {
        "active" | "archived" => session.deleted_at.is_none(),
        "deleting" => session.deleted_at.is_some(),
        _ => false,
    }
}

/// Loads and validates the session a terminal run event is written to.
///
/// The outer error is operational (a read failed or was refused). The inner
/// error is a durable defect of the run's stored linkage: a missing session,
/// an unreadable principal reference on a non-deleting session, or a session
/// that does not match the run's owner, scope or tenant.
///
/// For a session that is being deleted (`state == "deleting"` with
/// `deleted_at` set), an unreadable principal reference is accepted so that
/// closing the run does not keep retention from purging the session (#1531).
/// A readable principal reference whose owner disagrees with the session
/// still fails closed (#1532).
pub(crate) async fn terminal_event_session(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<Result<AiSessionRecord, OrmPublicError>, OrmPublicError> {
    let Some(session) = tx
        .find_by_id::<AiSessionRecord>(&run.session_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(Err(OrmPublicError::not_found()));
    };
    let deleting = session.state == "deleting" && session.deleted_at.is_some();
    let owner_matches =
        match serde_json::from_value::<PrincipalReference>(run.principal_reference.clone()) {
            Ok(principal_reference) => {
                let expected_principal_kind = match &principal_reference.kind {
                    agql_auth::PrincipalReferenceKind::UserSession => "user".to_owned(),
                    agql_auth::PrincipalReferenceKind::ApiToken { principal_kind } => {
                        format!("api_token:{principal_kind}")
                    }
                };
                session.owner_principal_kind == expected_principal_kind
                    && session.owner_subject == principal_reference.subject
                    && principal_reference
                        .tenant_id
                        .as_ref()
                        .is_none_or(|tenant_id| session.tenant_id.as_ref() == Some(tenant_id))
            }
            Err(_) => deleting,
        };
    if run.id.is_nil()
        || run.lease_generation <= 0
        || session.id != run.session_id
        || !session_accepts_terminal_event(&session)
        || !owner_matches
        || session.scope_kind.trim().is_empty()
        || session.scope_id.trim().is_empty()
        || session.stream_head < 0
        || session.stream_head == i64::MAX
    {
        return Ok(Err(OrmPublicError::new(OrmErrorCode::InternalError)));
    }
    Ok(Ok(session))
}

/// Appends the canonical session and owner-inbox terminal event in the
/// caller's exact run-transition transaction.
pub(crate) async fn append_terminal_run_event(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    final_state: AiRunState,
    outcome_code: Option<&str>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    append_terminal_run_event_with_filtering(tx, run, final_state, outcome_code, now, false).await
}

/// Appends the canonical session and owner-inbox terminal event with explicit
/// row-filtering evidence for closing open tool calls of the run.
pub(crate) async fn append_terminal_run_event_with_filtering(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    final_state: AiRunState,
    outcome_code: Option<&str>,
    now: OffsetDateTime,
    missing_row_is_defect: bool,
) -> Result<(), OrmPublicError> {
    append_terminal_run_event_with_step_policy(
        tx,
        run,
        final_state,
        outcome_code,
        now,
        MissingToolStepPolicy::from_filtering_excluded(missing_row_is_defect),
        missing_row_is_defect,
    )
    .await
}

/// Appends the canonical session and owner-inbox terminal event with an
/// explicit [`MissingToolStepPolicy`] for closing still-open tool calls.
pub(crate) async fn append_terminal_run_event_with_step_policy(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    final_state: AiRunState,
    outcome_code: Option<&str>,
    now: OffsetDateTime,
    missing_step_policy: MissingToolStepPolicy<'_>,
    filtering_excluded: bool,
) -> Result<(), OrmPublicError> {
    abandon_native_approval_candidates(tx, run.id, final_state, now.unix_timestamp()).await?;
    close_run_dependents(tx, run).await?;
    let terminal = AiRunTerminalEvent::from_run_state(final_state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
    let session = terminal_event_session(tx, run).await??;
    let sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if !matches!(
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                stream_head: Some(sequence),
                last_activity_at: Some(now.unix_timestamp()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let scope = AiScope {
        kind: session.scope_kind.clone(),
        id: session.scope_id.clone(),
        tenant_id: session.tenant_id.clone(),
    };
    let event_id = Uuid::new_v4();
    let inbox_event_id = Uuid::new_v4();
    // Retry admission is decided from committed rows only, BEFORE still-open
    // tool calls transition to `recovery_required`, so a consequential call
    // still in `waiting_approval` keeps its never-dispatched evidence while
    // `executing`/`source_retained` calls remain uncertain. The caller supplies
    // the outcome code from the completion it is committing, because `run` is
    // the pre-transition record and its `error_code` is still the previous
    // attempt's value.
    let failure = match terminal {
        AiRunTerminalEvent::Completed => None,
        AiRunTerminalEvent::Failed
        | AiRunTerminalEvent::Cancelled
        | AiRunTerminalEvent::RecoveryRequired => {
            let evidence = AiRunRetryEvidence {
                terminal,
                produced_assistant_output: run_produced_assistant_output(
                    tx,
                    run.session_id,
                    run.id,
                )
                .await?,
                provider_dispatch_possible: run_provider_dispatch_possible(
                    tx,
                    run,
                    filtering_excluded,
                )
                .await?,
                consequential_tool_dispatch_possible: run_consequential_tool_dispatch_possible(
                    tx,
                    run,
                    terminal,
                    filtering_excluded,
                )
                .await?,
            };
            Some(AiRunFailure::new(
                classify_run_retry(evidence, outcome_code),
                outcome_code.map(str::to_owned),
            ))
        }
    };
    if final_state != AiRunState::Completed {
        let reason = outcome_code.unwrap_or("run_closed_recovery_required");
        close_open_tool_calls_of_run(
            tx,
            run.id,
            reason,
            now.unix_timestamp(),
            missing_step_policy,
        )
        .await?;
    }
    let protected_event = terminal_event_metadata(terminal, failure.as_ref())?;
    let protected_inbox_event = terminal_event_metadata(terminal, failure.as_ref())?;
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: event_id,
        session_id: session.id,
        sequence,
        event_type: terminal.event_type().to_owned(),
        run_id: Some(run.id),
        causation_id: run.attempt_id.map(|attempt_id| attempt_id.to_string()),
        correlation_id: run.id.to_string(),
        protected_payload: protected_event,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiSessionWakeup {
        session_id: session.id,
        sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: inbox_event_id,
            principal_kind: session.owner_principal_kind.clone(),
            principal_subject: session.owner_subject.clone(),
            scope,
            session_id: session.id,
            event_type: terminal.event_type().to_owned(),
            protected_payload: protected_inbox_event,
            created_at: now.unix_timestamp(),
        },
    )
    .await?;
    crate::orm_support::heap_future(|| {
        crate::orm_session_triage::on_run_terminal(
            tx,
            &session,
            run.id,
            final_state,
            now.unix_timestamp(),
        )
    })
    .await?;
    Ok(())
}

pub(crate) async fn append_attempt_outcome(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    final_state: AiRunState,
    outcome_code: String,
    provider_response_id: Option<String>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    tx.insert::<AiRunAttemptOutcomeRecord>(CreateAiRunAttemptOutcomeRecordInput {
        attempt_id: lease.attempt_id,
        run_id: lease.run_id.0,
        lease_generation: lease.lease_generation,
        worker_id: lease.worker_id.clone(),
        final_state: final_state.as_str().to_owned(),
        outcome_code,
        provider_response_id,
        finished_at: now.unix_timestamp(),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
