//! Session event, inbox event, and wakeup emission for tool-call start transactions.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::MutationContext;

use super::super::super::prepared::PreparedToolLifecycleEvent;
use super::super::super::types::AiRunLease;
use super::types::StartedEventContext;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_support::heap_future;
use crate::persistence::*;
use crate::{AiOrmBackend, AiScope, AiSessionWakeup};

pub(super) async fn append_started_tool_call_events(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    event: PreparedToolLifecycleEvent,
    context: StartedEventContext,
    event_sequence: i64,
    lifecycle_kind: &'static str,
    now_unix: i64,
) -> Result<(), OrmPublicError> {
    heap_future(|| {
        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
            id: event.event_id,
            session_id: lease.session_id.0,
            sequence: event_sequence,
            event_type: lifecycle_kind.to_owned(),
            run_id: Some(lease.run_id.0),
            causation_id: Some(context.call_id.to_string()),
            correlation_id: context.correlation_id,
            protected_payload: event.protected_event,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: event.inbox_event_id,
            principal_kind: context.expected_owner_principal_kind,
            principal_subject: context.expected_owner_subject,
            scope: AiScope {
                kind: context.expected_scope_kind,
                id: context.expected_scope_id,
                tenant_id: context.expected_tenant_id,
            },
            session_id: lease.session_id.0,
            event_type: lifecycle_kind.to_owned(),
            protected_payload: event.protected_inbox_event,
            created_at: now_unix,
        },
    )
    .await?;
    tx.queue_event(AiSessionWakeup {
        session_id: lease.session_id.0,
        sequence: event_sequence,
    });
    Ok(())
}
