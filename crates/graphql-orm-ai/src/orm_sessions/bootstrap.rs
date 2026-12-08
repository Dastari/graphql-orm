use std::collections::{BTreeMap, BTreeSet};

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{OrderDirection, TransactionMode};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::service::OrmAiSessionService;
use super::support::session_view;
use crate::AiRunState;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiRunFailureDispositionRecord, AiRunFailureDispositionRecordWhereInput, AiRunRecord,
    AiRunRecordOrderByInput, AiRunRecordWhereInput, AiSessionRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};
use crate::{
    AiConversationBootstrap, AiConversationProviderActivitySummary, AiConversationRunSummary,
    AiConversationToolCallSummary, AiError, AiSessionAction, AiSessionId, AiSessionService as _,
};

impl OrmAiSessionService {
    pub(super) async fn conversation_bootstrap_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        message_limit: i64,
        terminal_run_limit: i64,
        tool_call_limit: i64,
    ) -> Result<AiConversationBootstrap, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if !(1..=200).contains(&message_limit)
            || !(1..=100).contains(&terminal_run_limit)
            || !(1..=500).contains(&tool_call_limit)
        {
            return Err(AiError::InvalidInput(
                "invalid conversation bootstrap limits".to_owned(),
            ));
        }
        // The terminal-run window follows the host's page maximum. The
        // tool-call window is read whole, up to the validated request size, in
        // pages no larger than that maximum, so `reset_required` reports only
        // more tool calls than the client asked for, never the page size.
        let pagination = self.database.pagination_config();
        let terminal_run_limit =
            crate::orm_read_bounds::client_page_limit(pagination, terminal_run_limit);
        for _ in 0..3 {
            let first = self
                .visible_session(principal, session_id, AiSessionAction::Read)
                .await?
                .ok_or(AiError::NotFound)?;
            let page = KeysetConnectionInput {
                last: Some(message_limit),
                ..KeysetConnectionInput::default()
            }
            .validate(message_limit, 200)
            .map_err(|_| AiError::InvalidInput("invalid message bootstrap window".to_owned()))?;
            let messages = self.messages(principal, session_id, page).await?;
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
            let active_runs = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        tx.query::<AiRunRecord>()
                            .filter(AiRunRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session_id.0),
                                    ..Default::default()
                                }),
                                state: Some(StringFilter {
                                    in_list: Some(active_states),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .order_by(AiRunRecordOrderByInput {
                                created_at: Some(OrderDirection::Asc),
                                ..Default::default()
                            })
                            .internal_limit(101)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .map_err(map_transaction)?;
            if active_runs.len() > 100 {
                return Err(AiError::InvalidInput(
                    "conversation has too many active runs".to_owned(),
                ));
            }
            let mut terminal_runs = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        tx.query::<AiRunRecord>()
                            .filter(AiRunRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session_id.0),
                                    ..Default::default()
                                }),
                                state: Some(StringFilter {
                                    in_list: Some(vec![
                                        "completed".to_owned(),
                                        "failed".to_owned(),
                                        "cancelled".to_owned(),
                                        "recovery_required".to_owned(),
                                    ]),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .order_by(AiRunRecordOrderByInput {
                                created_at: Some(OrderDirection::Desc),
                                ..Default::default()
                            })
                            .internal_limit(terminal_run_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .map_err(map_transaction)?;
            terminal_runs.reverse();
            // Project dispositions only for this bounded terminal window. Read
            // after the resume floor so a concurrent later decision is either
            // visible here or delivered by replay after that floor.
            let terminal_ids = terminal_runs.iter().map(|run| run.id).collect::<Vec<_>>();
            let dispositions = if terminal_ids.is_empty() {
                Vec::new()
            } else {
                self.database
                    .transaction(TransactionMode::Default, move |tx| {
                        Box::pin(async move {
                            tx.query::<AiRunFailureDispositionRecord>()
                                .filter(AiRunFailureDispositionRecordWhereInput {
                                    session_id: Some(UuidFilter {
                                        eq: Some(session_id.0),
                                        ..Default::default()
                                    }),
                                    source_run_id: Some(UuidFilter {
                                        in_list: Some(terminal_ids),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .default_order()
                                .internal_limit(terminal_run_limit)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)
                        })
                    })
                    .await
                    .map_err(map_transaction)?
            };
            let dispositions = dispositions
                .into_iter()
                .map(|record| {
                    crate::AiRunDisposition::from_persisted(&record.disposition)
                        .map(|disposition| (record.source_run_id, disposition))
                        .ok_or(AiError::PersistenceFailed)
                })
                .collect::<Result<BTreeMap<_, _>, _>>()?;

            let selected_run_ids = active_runs
                .iter()
                .chain(terminal_runs.iter())
                .map(|run| run.id)
                .collect::<BTreeSet<_>>();
            let tool_rows = if selected_run_ids.is_empty() {
                Some(Vec::new())
            } else {
                let selected_run_ids = selected_run_ids.into_iter().collect::<Vec<_>>();
                let page_maximum = pagination.max_limit.map(|maximum| maximum.max(1));
                // One look-ahead row past the window shows a real truncation.
                let window = tool_call_limit.checked_add(1).ok_or(AiError::InvalidInput(
                    "invalid conversation bootstrap limits".to_owned(),
                ))?;
                self.database
                    .transaction(TransactionMode::Default, move |tx| {
                        Box::pin(async move {
                            let filter = AiToolCallRecordWhereInput {
                                run_id: Some(UuidFilter {
                                    in_list: Some(selected_run_ids),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            };
                            // Read the whole window in pages no larger than the
                            // host's maximum. The order (`created_at`, then the
                            // primary key) is total, so consecutive offsets
                            // never skip a row. A row seen twice means a
                            // concurrent insert shifted the pages; the snapshot
                            // is retried instead of returned.
                            let mut rows = Vec::new();
                            let mut seen = BTreeSet::new();
                            loop {
                                let read = i64::try_from(rows.len()).map_err(|_| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?;
                                let remaining = window - read;
                                if remaining <= 0 {
                                    break;
                                }
                                let size = page_maximum
                                    .map_or(remaining, |maximum| maximum.min(remaining));
                                let page = tx
                                    .query::<AiToolCallRecord>()
                                    .filter(filter.clone())
                                    .default_order()
                                    .offset(read)
                                    .limit(size)
                                    .fetch_all()
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                let page_rows = page.len();
                                for row in page {
                                    if !seen.insert(row.id) {
                                        return Ok(None);
                                    }
                                    rows.push(row);
                                }
                                if i64::try_from(page_rows).unwrap_or(i64::MAX) < size {
                                    break;
                                }
                            }
                            Ok(Some(rows))
                        })
                    })
                    .await
                    .map_err(map_transaction)?
            };
            let Some(mut tool_rows) = tool_rows else {
                continue;
            };
            let tool_calls_truncated = tool_rows.len() > tool_call_limit as usize;
            tool_rows.truncate(tool_call_limit as usize);
            let second = self
                .visible_session(principal, session_id, AiSessionAction::Read)
                .await?
                .ok_or(AiError::NotFound)?;
            if !bootstrap_snapshot_is_stable(&first, &second) {
                continue;
            }
            let has_older_messages = messages.page_info.has_previous_page;
            let backward_cursor = messages.page_info.start_cursor.clone();
            let reset_required =
                first.message_head > 0 && messages.edges.is_empty() || tool_calls_truncated;
            let message_views = messages.edges.into_iter().map(|edge| edge.node).collect();
            let active_views = active_runs.iter().map(run_summary).collect::<Vec<_>>();
            let terminal_views = terminal_runs
                .iter()
                .map(|record| {
                    let mut summary = run_summary(record);
                    summary.failure_disposition = dispositions.get(&record.id).copied();
                    summary
                })
                .collect::<Vec<_>>();
            let tool_calls = tool_rows.iter().map(tool_call_summary).collect::<Vec<_>>();
            let mut provider_activity = BTreeMap::new();
            for row in &tool_rows {
                if let (Some(kind), Some(model)) = (&row.provider_kind, &row.provider_model) {
                    provider_activity.insert(
                        (row.run_id, kind.clone(), model.clone()),
                        AiConversationProviderActivitySummary {
                            run_id: row.run_id,
                            provider_kind: kind.clone(),
                            provider_model: model.clone(),
                            state: row.state.clone(),
                            updated_at: row.completed_at.unwrap_or(row.created_at),
                        },
                    );
                }
            }
            return Ok(AiConversationBootstrap {
                session: session_view(&first)?,
                messages: message_views,
                backward_cursor,
                has_older_messages,
                watermark: first.stream_head,
                active_runs: active_views,
                terminal_runs: terminal_views,
                tool_calls,
                provider_activity: provider_activity.into_values().collect(),
                reset_required,
            });
        }
        Err(AiError::Conflict)
    }
}

/// Returns whether two reads of the same session admit one bootstrap snapshot.
///
/// The predicate deliberately ignores `stream_head`, `last_activity_at`, and
/// `row_version`. A coalesced live delta advances all three at roughly the
/// streaming coalescer rate while an assistant is answering, but it appends
/// only a session event: it cannot change the session shell, the message
/// window, a run row, or a tool-call row that the bootstrap returns. Including
/// that churn in the predicate made the bounded snapshot fail structurally for
/// exactly the sessions a user is most likely to open.
///
/// Every remaining field either appears in the returned session view or bounds
/// the returned message window, so an unstable value means the assembled
/// snapshot could not have existed at one instant.
pub(super) fn bootstrap_snapshot_is_stable(
    first: &AiSessionRecord,
    second: &AiSessionRecord,
) -> bool {
    first.execution_selection == second.execution_selection
        && first.id == second.id
        && first.message_head == second.message_head
        && first.state == second.state
        && first.archived_at == second.archived_at
        && first.deleted_at == second.deleted_at
        && first.title == second.title
        && first.title_revision == second.title_revision
        && first.owner_principal_kind == second.owner_principal_kind
        && first.owner_subject == second.owner_subject
        && first.tenant_id == second.tenant_id
        && first.scope_kind == second.scope_kind
        && first.scope_id == second.scope_id
}

fn run_summary(record: &AiRunRecord) -> AiConversationRunSummary {
    AiConversationRunSummary {
        id: record.id,
        input_message_id: record.input_message_id,
        state: record.state.clone(),
        attempt_id: record.attempt_id,
        lease_generation: record.lease_generation,
        outcome_code: record.error_code.clone(),
        failure_disposition: None,
        created_at: record.created_at,
    }
}

fn tool_call_summary(record: &AiToolCallRecord) -> AiConversationToolCallSummary {
    AiConversationToolCallSummary {
        id: record.id,
        run_id: record.run_id,
        tool_id: record.tool_id.clone(),
        state: record.state.clone(),
        outcome_code: record.authorization_code.clone(),
        provider_turn_index: record.provider_turn_index,
        tool_call_index: record.tool_call_index,
        created_at: record.created_at,
        completed_at: record.completed_at,
    }
}
