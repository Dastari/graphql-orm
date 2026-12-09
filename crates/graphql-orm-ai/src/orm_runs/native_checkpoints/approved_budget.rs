//! Resume-claimed native approval budget-fence validation on `OrmAiRunService`.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::super::fencing::{
    canonical_second, coordinator_checkpoint_hash, load_and_validate_active_lease, persisted_state,
};
use super::super::types::{AiRunLease, OrmAiRunService};
use super::cohort::cohort;
use super::source::{candidate, source};
use super::types::{NativeCheckError, NativeTurn, PendingPhase, conflict, missing};
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput,
    AiToolCallRecord,
};
use crate::{AiApprovalId, AiError, AiRunState, AiToolCallId};

impl OrmAiRunService {
    /// Proves that only the pending native call moved to an approved fresh fence.
    /// Historical usage/source/callback rows must retain their original generation.
    pub(crate) async fn validate_native_approved_budget(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        budget_id: Uuid,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    // Graph checks report their kind; this caller keeps the
                    // outward errors they always produced.
                    let checked: Result<(), NativeCheckError> = async {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        if persisted_state(&run)? != AiRunState::WaitingTool {
                            return Err(conflict());
                        }
                        let candidate = candidate(tx, tool_call_id.0).await?;
                        let budget = tx
                            .find_by_id::<AiBudgetReservationRecord>(&budget_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(missing)?;
                        let approval = tx
                            .find_by_id::<AiApprovalRecord>(&approval_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(missing)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&tool_call_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(missing)?;
                        let source = source(
                            tx,
                            &candidate,
                            &budget,
                            call.provider_response_id.as_deref(),
                        )
                        .await?;
                        if source.run_id != run.id
                            || source.lease_generation.checked_add(1)
                                != Some(lease.lease_generation)
                            || source.attempt_id == lease.attempt_id
                            || budget.session_id != run.session_id
                            || candidate.final_approval_id != Some(approval.id)
                            || candidate.binding_hash != approval.binding_hash
                            || candidate.preview_hash != approval.action_preview_hash
                            || approval.tool_call_id != call.id
                            || approval.session_id != run.session_id
                            || approval.state != "resume_claimed"
                            || approval.maximum_uses != 1
                            || approval.consumed_uses != 0
                            || approval.consumed_at.is_some()
                            || approval.decided_at.is_none()
                            || approval.approver_subject.is_none()
                            || approval.expires_at <= now.unix_timestamp()
                            || approval.argument_hash != call.argument_hash
                            || approval.tool_fingerprint != call.tool_fingerprint
                            || call.budget_reservation_id != Some(budget_id)
                        {
                            return Err(conflict());
                        }
                        let parked = tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(run.latest_checkpoint_id.ok_or_else(conflict)?),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(missing)?;
                        let protected = parked
                            .protected_state
                            .as_ref()
                            .filter(|value| {
                                serde_json::to_vec(value)
                                    .is_ok_and(|bytes| bytes.len() <= 64 * 1024 * 1024)
                            })
                            .ok_or_else(conflict)?;
                        if parked.run_id != run.id
                            || parked.attempt_id != source.attempt_id
                            || parked.lease_generation != source.lease_generation
                            || parked.checkpoint_kind != "approval_wait_parked"
                            || parked.budget_reservation_id != Some(budget_id)
                            || parked.assistant_message_id.is_some()
                            || parked.provider_response_id != source.provider_response_id
                            || coordinator_checkpoint_hash(
                                lease.run_id,
                                parked.attempt_id,
                                parked.lease_generation,
                                parked.id,
                                &parked.checkpoint_kind,
                                &budget.provider_kind,
                                &budget.provider_model,
                                parked.provider_response_id.as_deref(),
                                budget_id,
                                protected,
                            )
                            .map_err(|_| conflict())?
                                != parked.checkpoint_hash
                        {
                            return Err(conflict());
                        }
                        let original = tx
                            .query::<AiRunAttemptOutcomeRecord>()
                            .filter(AiRunAttemptOutcomeRecordWhereInput {
                                attempt_id: Some(UuidFilter {
                                    eq: Some(source.attempt_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(missing)?;
                        if original.run_id != run.id
                            || original.lease_generation != source.lease_generation
                            || original.final_state != crate::AiRunState::WaitingApproval.as_str()
                            || original.outcome_code != "approval_wait_parked"
                            || original.provider_response_id != source.provider_response_id
                        {
                            return Err(conflict());
                        }
                        let bindings = tx
                        .query::<AiProviderSessionBindingRecord>()
                        .filter(
                            crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(run.session_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                        if bindings.len() != 1 {
                            return Err(conflict());
                        }
                        let binding = &bindings[0];
                        if binding.state != "parked_wait"
                            || binding.parked_wait_kind.as_deref() != Some("approval")
                            || binding.parked_wait_id != Some(approval.id)
                            || binding.claimed_run_id != Some(run.id)
                            || binding.parked_confirmed_at.is_none()
                            || binding.parked_checkpoint_id != Some(parked.id)
                            || binding.parked_checkpoint_fingerprint.as_deref()
                                != Some(parked.checkpoint_hash.as_str())
                            || binding
                                .parked_expires_at
                                .is_none_or(|expiry| expiry <= now.unix_timestamp())
                        {
                            return Err(conflict());
                        }
                        cohort(
                            tx,
                            NativeTurn {
                                run_id: run.id,
                                attempt_id: source.attempt_id,
                                generation: source.lease_generation,
                                response_id: source
                                    .provider_response_id
                                    .as_deref()
                                    .ok_or_else(conflict)?,
                                budget: &budget,
                            },
                            &candidate,
                            PendingPhase::Claimed {
                                generation: lease.lease_generation,
                            },
                            None,
                        )
                        .await?;
                        Ok(())
                    }
                    .await;
                    checked.map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
