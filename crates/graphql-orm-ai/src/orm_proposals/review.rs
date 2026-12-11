use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use crate::orm_support::{content_context, map_orm, map_transaction, page_input, record_scope};
use crate::persistence::{
    AiProposalRecord, AiProposalRecordWhereInput, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiSessionEventRecordInput, UpdateAiProposalRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{
    AiError, AiProposalAction, AiProposalConnection, AiProposalDraft, AiProposalEdge, AiProposalId,
    AiProposalReviewDecision, AiProposalService, AiProposalTypeId, AiProposalView, AiSessionId,
    AiSessionWakeup, ReviewAiProposalInput,
};

use super::service::OrmAiProposalService;
use super::validation::canonical_second;

#[async_trait]
impl AiProposalService for OrmAiProposalService {
    async fn proposals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiProposalConnection, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting" || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !crate::orm_approvals::principal_tenant_permits(&principal, &scope)
            || !self
                .access_policy
                .can_access_proposal(&principal, &scope, session_id, AiProposalAction::Read)
                .await
        {
            return Err(AiError::NotFound);
        }
        let connection = {
            let filter = AiProposalRecordWhereInput {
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
                    AiProposalRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let mut edges = Vec::with_capacity(connection.edges.len());
        for edge in connection.edges {
            edges.push(AiProposalEdge {
                node: self.view(&principal, &edge.node).await?,
                cursor: edge.cursor,
            });
        }
        let mut page_info = connection.page_info;
        page_info.total_count = None;
        Ok(AiProposalConnection { edges, page_info })
    }

    async fn proposal(
        &self,
        principal: &AuthPrincipal,
        proposal_id: AiProposalId,
    ) -> Result<Option<AiProposalView>, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let Some(record) = AiProposalRecord::find_by_id(&self.database, &proposal_id.0)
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

    async fn review_proposal(
        &self,
        principal: &AuthPrincipal,
        input: ReviewAiProposalInput,
    ) -> Result<AiProposalView, AiError> {
        if input.expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid proposal review version".to_owned(),
            ));
        }
        let principal = self.current_request_principal(principal).await?;
        let current = AiProposalRecord::find_by_id(&self.database, &input.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (scope, policy) = self
            .visible_context(&principal, &current, AiProposalAction::Review)
            .await?;
        let now = canonical_second(self.clock.now());
        if current.row_version != input.expected_version
            || current.state != "pending_review"
            || current
                .expires_at
                .is_some_and(|expiry| expiry <= now.unix_timestamp())
        {
            return Err(AiError::Conflict);
        }
        let (state, replacement_payload, replacement_item_count) = match input.decision {
            AiProposalReviewDecision::Accept => {
                if input.edited_payload.is_some() || input.edited_item_count.is_some() {
                    return Err(AiError::InvalidInput(
                        "unedited proposal acceptance cannot include edits".to_owned(),
                    ));
                }
                ("accepted", None, None)
            }
            AiProposalReviewDecision::AcceptEdited => {
                let payload = input.edited_payload.ok_or_else(|| {
                    AiError::InvalidInput("edited proposal payload is required".to_owned())
                })?;
                let item_count = input.edited_item_count.ok_or_else(|| {
                    AiError::InvalidInput("edited proposal item count is required".to_owned())
                })?;
                let item_count = u32::try_from(item_count).map_err(|_| {
                    AiError::InvalidInput("edited proposal item count is invalid".to_owned())
                })?;
                let proposal_type = AiProposalTypeId::parse(current.proposal_type.clone())?;
                let sources = serde_json::from_value(
                    current
                        .source_references
                        .clone()
                        .ok_or(AiError::PersistenceFailed)?,
                )
                .map_err(|_| AiError::PersistenceFailed)?;
                let validated = self.catalog.validate(AiProposalDraft {
                    proposal_type,
                    session_id: AiSessionId(current.session_id),
                    run_id: crate::AiRunId(current.run_id),
                    scope: scope.clone(),
                    payload: payload.0.clone(),
                    sources,
                    item_count,
                })?;
                if validated.descriptor.schema_version != current.schema_version {
                    return Err(AiError::Conflict);
                }
                let protected = self
                    .protect_value(
                        &policy,
                        content_context(
                            "graphql_orm_ai_proposals",
                            current.id,
                            "protected_payload",
                            &scope,
                        ),
                        payload.0,
                    )
                    .await?;
                (
                    "accepted_edited",
                    Some(protected),
                    Some(i64::from(item_count)),
                )
            }
            AiProposalReviewDecision::Reject => {
                if input.edited_payload.is_some() || input.edited_item_count.is_some() {
                    return Err(AiError::InvalidInput(
                        "rejected proposal cannot include edits".to_owned(),
                    ));
                }
                ("rejected", None, None)
            }
        };
        let event_id = Uuid::new_v4();
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                serde_json::json!({"proposalId": current.id, "state": state}),
            )
            .await?;
        let proposal_id = current.id;
        let expected_version = input.expected_version;
        let reviewer = principal.subject().to_owned();
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiProposalRecord>(&proposal_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.row_version != expected_version
                        || current.state != "pending_review"
                        || current
                            .expires_at
                            .is_some_and(|expiry| expiry <= now.unix_timestamp())
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&current.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.state == "deleting" || session.deleted_at.is_some() {
                        return Err(OrmPublicError::not_found());
                    }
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
                    let proposal_update = tx
                        .compare_and_swap::<AiProposalRecord>(
                            &current.id,
                            current.row_version,
                            AiProposalRecordWhereInput::default(),
                            UpdateAiProposalRecordInput {
                                protected_payload: replacement_payload.map(Some),
                                item_count: replacement_item_count,
                                state: Some(state.to_owned()),
                                reviewed_by_subject: Some(Some(reviewer)),
                                reviewed_at: Some(Some(now.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated = match proposal_update {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id: session.id,
                        sequence: event_sequence,
                        event_type: "proposal_reviewed".to_owned(),
                        run_id: Some(current.run_id),
                        causation_id: Some(proposal_id.to_string()),
                        correlation_id: proposal_id.to_string(),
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
            .await
            .map_err(map_transaction)?;
        self.view(&principal, &updated).await
    }
}
