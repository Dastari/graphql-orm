use crate::orm_read_bounds::InternalReadBound as _;
use std::collections::{HashMap, HashSet};

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use crate::orm_runs::retry_transaction;
use crate::orm_support::{content_context, map_orm, map_transaction, page_input, record_scope};
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiSessionEventRecordInput, UpdateAiApprovalRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{
    AiApprovalAction, AiApprovalConnection, AiApprovalDecision, AiApprovalEdge, AiApprovalId,
    AiApprovalService, AiApprovalView, AiError, AiSessionId, AiSessionWakeup,
    DecideAiApprovalInput, RevokeAiApprovalInput,
};

use super::binding::{canonical_second, principal_tenant_permits};
use super::context::HIGH_IMPACT_RISK;
use super::service::OrmAiApprovalService;

const APPROVAL_BATCH_LOOKUP_SIZE: usize = 200;

impl OrmAiApprovalService {
    async fn transition_decision(
        &self,
        principal: &AuthPrincipal,
        id: Uuid,
        expected_version: i64,
        action: AiApprovalAction,
        expected_states: &'static [&'static str],
        next_state: &'static str,
    ) -> Result<AiApprovalView, AiError> {
        if expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid approval decision version".to_owned(),
            ));
        }
        let principal = self.current_request_principal(principal).await?;
        let current = AiApprovalRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (scope, policy, _, _) = self.visible_context(&principal, &current, action).await?;
        let now = canonical_second(self.clock.now());
        // Visibility (including the tenant predicate) is settled above. A
        // decision that lost to the run's closure (cancellation, completion,
        // recovery) gets the stable refusal, not the version conflict the
        // closure's approval update would otherwise cause.
        let call = AiToolCallRecord::find_by_id(&self.database, &current.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        // HighImpact risk forces step-up whatever the approval row recorded,
        // so an approval staged without the flag cannot be decided without it.
        if current.recent_mfa_required || call.risk == HIGH_IMPACT_RISK {
            self.require_recent_mfa(&principal)?;
        }
        if call.approval_id == Some(current.id) {
            let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
            if run.session_id == current.session_id
                && run.state != crate::AiRunState::WaitingApproval.as_str()
            {
                return Err(AiError::InvalidInput(
                    crate::AI_APPROVAL_RUN_NOT_WAITING.to_owned(),
                ));
            }
        }
        if current.row_version != expected_version
            || !expected_states.contains(&current.state.as_str())
            || current.expires_at <= now.unix_timestamp()
        {
            return Err(AiError::Conflict);
        }
        let event_id = Uuid::new_v4();
        let actor_subject = principal.subject().to_owned();
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                serde_json::json!({
                    "approvalId": id,
                    "state": next_state,
                    "actorSubject": actor_subject
                }),
            )
            .await?;
        let record_decision = expected_states.contains(&"pending");
        let event_type = if next_state == "revoked" {
            "approval_revoked"
        } else {
            "approval_decided"
        };
        let updated = retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
            let actor_subject = actor_subject.clone();
            let protected_event = protected_event.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiApprovalRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        // An approval is decided for one waiting run. Once the
                        // run has left its wait no decision can take effect, so
                        // every decision is refused with a stable code rather
                        // than committing a change nothing will act on.
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&current.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&call.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if call.approval_id != Some(current.id)
                            || run.session_id != current.session_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if run.state != crate::AiRunState::WaitingApproval.as_str() {
                            return Err(OrmPublicError::with_message(
                                OrmErrorCode::InvalidInput,
                                crate::AI_APPROVAL_RUN_NOT_WAITING,
                            ));
                        }
                        // Checked after the run state, so a closure that wins
                        // a serialization race against this decision is still
                        // reported with the stable refusal on retry.
                        if current.row_version != expected_version
                            || !expected_states.contains(&current.state.as_str())
                            || current.expires_at <= now.unix_timestamp()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&current.session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let session_update = tx
                            .compare_and_swap::<AiSessionRecord>(
                                &session.id,
                                session.row_version,
                                AiSessionRecordWhereInput::default(),
                                UpdateAiSessionRecordInput {
                                    stream_head: Some(event_sequence),
                                    last_activity_at: Some(now.unix_timestamp()),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let approval_update = tx
                            .compare_and_swap::<AiApprovalRecord>(
                                &current.id,
                                current.row_version,
                                AiApprovalRecordWhereInput::default(),
                                UpdateAiApprovalRecordInput {
                                    state: Some(next_state.to_owned()),
                                    approver_subject: record_decision
                                        .then_some(Some(actor_subject.clone())),
                                    decided_at: record_decision
                                        .then_some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated = match approval_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event_id,
                            session_id: session.id,
                            sequence: event_sequence,
                            event_type: event_type.to_owned(),
                            run_id: None,
                            causation_id: Some(id.to_string()),
                            correlation_id: id.to_string(),
                            protected_payload: protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        Ok(updated)
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        self.view(&principal, &updated).await
    }
}

#[async_trait]
impl AiApprovalService for OrmAiApprovalService {
    async fn approvals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiApprovalConnection, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting" || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !principal_tenant_permits(&principal, &scope)
            || !self
                .access_policy
                .can_access_approval(&principal, &scope, session_id, AiApprovalAction::Read)
                .await
        {
            return Err(AiError::NotFound);
        }
        let connection = {
            let filter = AiApprovalRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id.0),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                page_input(&page, false),
                move |chunk| {
                    AiApprovalRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let mut edges = Vec::with_capacity(connection.edges.len());
        if !connection.edges.is_empty() {
            let policy = self.protection_policy(&principal, &scope).await?;
            let call_ids = connection
                .edges
                .iter()
                .map(|edge| edge.node.tool_call_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let (calls_by_id, runs_by_id) = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        let mut calls_by_id = HashMap::with_capacity(call_ids.len());
                        for chunk in call_ids.chunks(APPROVAL_BATCH_LOOKUP_SIZE) {
                            let limit = i64::try_from(chunk.len())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let rows = tx
                                .query::<AiToolCallRecord>()
                                .filter(AiToolCallRecordWhereInput {
                                    id: Some(UuidFilter {
                                        in_list: Some(chunk.to_vec()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(limit)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            for call in rows {
                                calls_by_id.insert(call.id, call);
                            }
                        }
                        let run_ids = calls_by_id
                            .values()
                            .map(|call| call.run_id)
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect::<Vec<_>>();
                        let mut runs_by_id = HashMap::with_capacity(run_ids.len());
                        for chunk in run_ids.chunks(APPROVAL_BATCH_LOOKUP_SIZE) {
                            let limit = i64::try_from(chunk.len())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let rows = tx
                                .query::<AiRunRecord>()
                                .filter(AiRunRecordWhereInput {
                                    id: Some(UuidFilter {
                                        in_list: Some(chunk.to_vec()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(limit)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            for run in rows {
                                runs_by_id.insert(run.id, run);
                            }
                        }
                        Ok((calls_by_id, runs_by_id))
                    })
                })
                .await
                .map_err(map_transaction)?;
            for edge in connection.edges {
                if edge.node.session_id != session_id.0 {
                    continue;
                }
                match self
                    .view_in_authorized_session(
                        &principal,
                        session_id,
                        &scope,
                        &policy,
                        &edge.node,
                        &calls_by_id,
                        &runs_by_id,
                    )
                    .await
                {
                    Ok(node) => edges.push(AiApprovalEdge {
                        node,
                        cursor: edge.cursor,
                    }),
                    Err(AiError::NotFound | AiError::Forbidden) => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        let mut page_info = connection.page_info;
        page_info.total_count = None;
        Ok(AiApprovalConnection { edges, page_info })
    }

    async fn approval(
        &self,
        principal: &AuthPrincipal,
        approval_id: AiApprovalId,
    ) -> Result<Option<AiApprovalView>, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let Some(record) = AiApprovalRecord::find_by_id(&self.database, &approval_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        match self.view(&principal, &record).await {
            Ok(view) => Ok(Some(view)),
            Err(AiError::NotFound | AiError::Forbidden) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn decide_approval(
        &self,
        principal: &AuthPrincipal,
        input: DecideAiApprovalInput,
    ) -> Result<AiApprovalView, AiError> {
        let next_state = match input.decision {
            AiApprovalDecision::Approve => "approved",
            AiApprovalDecision::Deny => "denied",
        };
        self.transition_decision(
            principal,
            input.id,
            input.expected_version,
            AiApprovalAction::Decide,
            &["pending"],
            next_state,
        )
        .await
    }

    async fn revoke_approval(
        &self,
        principal: &AuthPrincipal,
        input: RevokeAiApprovalInput,
    ) -> Result<AiApprovalView, AiError> {
        self.transition_decision(
            principal,
            input.id,
            input.expected_version,
            AiApprovalAction::Revoke,
            &["approved", "resume_claimed"],
            "revoked",
        )
        .await
    }
}
