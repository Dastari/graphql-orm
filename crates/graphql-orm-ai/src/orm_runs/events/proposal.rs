//! Fenced proposal creation and session event emission.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::fencing::{
    canonical_second, exact_state, lease_from_record, load_and_validate_active_lease,
    persisted_state, retry_transaction,
};
use super::super::prepared::PreparedProposal;
use super::super::types::{AiRunLease, OrmAiRunService};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiProposalRecord, AiRunRecord, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiProposalRecordInput, CreateAiSessionEventRecordInput,
    UpdateAiRunRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, AiRunState, AiSessionWakeup};

impl OrmAiRunService {
    pub(crate) async fn append_proposal(
        &self,
        lease: &AiRunLease,
        proposal: PreparedProposal,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let proposal = proposal.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if persisted_state(&current)? != AiRunState::Running {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind
                                != proposal.expected_owner_principal_kind
                            || session.owner_subject != proposal.expected_owner_subject
                            || session.scope_kind != proposal.expected_scope_kind
                            || session.scope_id != proposal.expected_scope_id
                            || session.tenant_id != proposal.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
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
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let run_update = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated_run = match run_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiProposalRecord>(CreateAiProposalRecordInput {
                            id: proposal.id,
                            session_id: lease.session_id.0,
                            run_id: lease.run_id.0,
                            scope_kind: proposal.expected_scope_kind,
                            scope_id: proposal.expected_scope_id,
                            proposal_type: proposal.proposal_type,
                            schema_version: proposal.schema_version,
                            item_count: proposal.item_count,
                            protected_payload: Some(proposal.protected_payload),
                            source_references: Some(proposal.source_references),
                            payload_purged_at: None,
                            state: "pending_review".to_owned(),
                            created_by_subject: proposal.created_by_subject,
                            reviewed_by_subject: None,
                            applied_resource_ref: None,
                            application_audit_ref: None,
                            reviewed_at: None,
                            expires_at: proposal.expires_at,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: proposal.event_id,
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                            event_type: "proposal_created".to_owned(),
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(lease.input_message_id.to_string()),
                            correlation_id: proposal.correlation_id,
                            protected_payload: proposal.protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                        });
                        lease_from_record(&updated_run)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
