use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use crate::orm_support::{content_context, map_orm, map_transaction};
use crate::persistence::{
    AiProposalRecord, AiProposalRecordWhereInput, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiSessionEventRecordInput, UpdateAiProposalRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{
    AiError, AiProposalAction, AiProposalAppliedOutcome, AiProposalOutcomeRecorder, AiSessionWakeup,
};

use super::service::OrmAiProposalService;
use super::validation::{canonical_second, validate_outcome};

#[async_trait]
impl AiProposalOutcomeRecorder for OrmAiProposalService {
    async fn record_applied_outcome(
        &self,
        principal: &AuthPrincipal,
        outcome: AiProposalAppliedOutcome,
    ) -> Result<(), AiError> {
        validate_outcome(&outcome)?;
        let principal = self.current_request_principal(principal).await?;
        if principal.subject() != outcome.applied_by_subject {
            return Err(AiError::Forbidden);
        }
        let current = AiProposalRecord::find_by_id(&self.database, &outcome.proposal_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (scope, policy) = self
            .visible_context(&principal, &current, AiProposalAction::RecordAppliedOutcome)
            .await?;
        let resource_ref = format!("{}:{}", outcome.resource_type, outcome.resource_id);
        if current.state == "applied" {
            if current.applied_resource_ref.as_deref() == Some(resource_ref.as_str())
                && current.application_audit_ref.as_deref()
                    == Some(outcome.application_audit_ref.as_str())
            {
                return Ok(());
            }
            return Err(AiError::Conflict);
        }
        if !matches!(current.state.as_str(), "accepted" | "accepted_edited") {
            return Err(AiError::Conflict);
        }
        let now = canonical_second(self.clock.now());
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
                serde_json::json!({
                    "proposalId": current.id,
                    "state": "applied",
                    "resourceType": outcome.resource_type,
                    "resourceId": outcome.resource_id,
                    "applicationAuditRef": outcome.application_audit_ref
                }),
            )
            .await?;
        let expected_version = current.row_version;
        let proposal_id = current.id;
        let audit_ref = outcome.application_audit_ref;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiProposalRecord>(&proposal_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.row_version != expected_version
                        || !matches!(current.state.as_str(), "accepted" | "accepted_edited")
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
                    let update = tx
                        .compare_and_swap::<AiProposalRecord>(
                            &current.id,
                            current.row_version,
                            AiProposalRecordWhereInput::default(),
                            UpdateAiProposalRecordInput {
                                state: Some("applied".to_owned()),
                                applied_resource_ref: Some(Some(resource_ref)),
                                application_audit_ref: Some(Some(audit_ref)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id: session.id,
                        sequence: event_sequence,
                        event_type: "proposal_applied".to_owned(),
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
                    Ok(())
                })
            })
            .await
            .map_err(map_transaction)
    }
}
