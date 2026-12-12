//! Fenced claims of runs whose approval was granted.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::dependents::expire_unclaimable_approval;
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiApprovedRunClaim, OrmAiRunService, canonical_second, coordinator_checkpoint_hash,
    exact_state, lease_from_record, native_checkpoints, validate_worker_id,
};
use crate::orm_support::map_transaction;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiBudgetReservationRecord,
    AiNativeApprovalCandidateRecord, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunAttemptRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiToolCallRecord, AiToolCallRecordWhereInput, CreateAiAuditEventRecordInput,
    CreateAiRunAttemptRecordInput, UpdateAiApprovalRecordInput, UpdateAiRunRecordInput,
    UpdateAiRunStepRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiApprovalId, AiError, AiRunId, AiRunState, AiRunTerminalEvent, AiToolCallId};

impl OrmAiRunService {
    /// Claims one approved, unconsumed `WaitingApproval` run for immediate
    /// fresh validation and one-shot consumption.
    ///
    /// Legacy stateless waits preserve their existing in-attempt handoff.
    /// Retained-provider waits require an exactly confirmed parked-session
    /// graph and atomically create a fresh attempt/generation while refencing
    /// the staged call and step. The completed source attempt and parked
    /// checkpoint remain immutable evidence; an unconfirmed graph stays
    /// unclaimed so maintenance can repair confirmation without replay.
    /// Expired approved rows encountered in the bounded window are atomically
    /// marked expired and audited so they cannot permanently block newer
    /// eligible approvals.
    /// The caller must rehydrate current principal/rules, rebuild the preview,
    /// consume the approval, and execute the ordinary resolver; this claim
    /// authorizes none of those actions.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, malformed approval/tool/run
    /// linkage, an invalid durable lease, lease-time overflow, or persistence
    /// failure.
    pub async fn claim_next_approved(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiApprovedRunClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.limits.maximum_transaction_retries {
            match crate::orm_support::heap_future(|| {
                self.claim_approved_once(worker_id.to_owned(), now)
            })
            .await
            {
                Ok(result) => return Ok(result),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "approved run claims preserve ORM failure classification across a fenced retry"
    )]
    async fn claim_approved_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
    ) -> Result<Option<AiApprovedRunClaim>, TransactionError> {
        let database = self.database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let epoch = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let mut approvals = tx
                        .query::<AiApprovalRecord>()
                        .filter(AiApprovalRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("approved".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limits.maximum_candidate_scan as i64)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    approvals.sort_by_key(|approval| (approval.created_at, approval.id));

                    for approval in approvals {
                        if approval.expires_at <= now.unix_timestamp() {
                            let expired = crate::orm_support::heap_future(|| {
                                tx.compare_and_swap::<AiApprovalRecord>(
                                    &approval.id,
                                    approval.row_version,
                                    AiApprovalRecordWhereInput {
                                        state: Some(StringFilter {
                                            eq: Some("approved".to_owned()),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    },
                                    UpdateAiApprovalRecordInput {
                                        state: Some("expired".to_owned()),
                                        ..Default::default()
                                    },
                                )
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            if !matches!(expired, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            crate::orm_support::heap_future(|| {
                                tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                    actor_principal_kind: "ai_worker".to_owned(),
                                    actor_subject: worker_id.clone(),
                                    action: "ai.approval.expired".to_owned(),
                                    resource_kind: "ai_approval".to_owned(),
                                    resource_reference: approval.id.to_string(),
                                    outcome: "denied".to_owned(),
                                    reason_code: "approval_expired_before_handoff".to_owned(),
                                    correlation_id: approval.id.to_string(),
                                    causation_id: Some(approval.tool_call_id.to_string()),
                                    policy_version: Some(approval.policy_version),
                                })
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            continue;
                        }
                        let validated = crate::orm_support::heap_future(|| async {
                        if approval.maximum_uses != 1
                            || approval.consumed_uses != 0
                            || approval.consumed_at.is_some()
                            || approval.decided_at.is_none()
                            || approval.approver_subject.is_none()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&call.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if approval.session_id == run.session_id
                            && call.approval_id == Some(approval.id)
                            && AiRunState::from_persisted(&run.state).is_some_and(|state| {
                                state != AiRunState::WaitingApproval
                                    && AiRunTerminalEvent::from_run_state(state).is_some()
                            })
                        {
                            // The run left its wait (for example the wait
                            // reconciler closed it) while the approval stayed
                            // open. The approval can never be consumed.
                            return Ok(ApprovedHandoff::Expire("approval_run_closed"));
                        }
                        if approval.session_id != run.session_id
                            || call.approval_id != Some(approval.id)
                            || call.state != ToolCallState::WaitingApproval.as_str()
                            || call.completed_at.is_some()
                            || call.protected_result.is_some()
                            || call.risk == "read_only"
                            || persisted_state(&run)? != AiRunState::WaitingApproval
                            || run.lease_generation <= 0
                            || call.lease_generation != run.lease_generation
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        let reference: PrincipalReference =
                            serde_json::from_value(run.principal_reference.clone())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if crate::principal_projection::is_delegated_reference(&reference) {
                            // A legacy run whose stored reference is delegated
                            // or sessionless never resumes. Expire the approval
                            // so it cannot be consumed; the approval-wait
                            // reconciler then closes the run with the same
                            // safe code, without resolving the reference.
                            return Ok(ApprovedHandoff::Expire(
                                crate::principal_projection::DELEGATED_REFERENCE_CODE,
                            ));
                        }
                        let parked_checkpoint =
                            if run.error_code.as_deref() == Some("approval_wait_parked") {
                                let checkpoint_id = run.latest_checkpoint_id.ok_or_else(|| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?;
                                Some(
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
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(|| {
                                            OrmPublicError::new(OrmErrorCode::InternalError)
                                        })?,
                                )
                            } else {
                                None
                            };
                        let legacy_wait = run.attempt_id.is_some()
                            && run
                                .lease_owner
                                .as_deref()
                                .is_some_and(|owner| validate_worker_id(owner).is_ok())
                            && run.lease_expires_at.is_some()
                            && run.lease_heartbeat_at.is_some()
                            && run.error_code.is_none()
                            && parked_checkpoint.is_none();
                        let parked_wait = run.attempt_id.is_none()
                            && run.lease_owner.is_none()
                            && run.lease_expires_at.is_none()
                            && run.lease_heartbeat_at.is_none()
                            && parked_checkpoint.is_some();
                        if !legacy_wait && !parked_wait {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        if let Some(checkpoint) = parked_checkpoint.as_ref() {
                            let protected_state = checkpoint
                                .protected_state
                                .as_ref()
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let reservation_id = checkpoint
                                .budget_reservation_id
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let reservation = tx
                                .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let expected_hash = coordinator_checkpoint_hash(
                                AiRunId(run.id),
                                checkpoint.attempt_id,
                                checkpoint.lease_generation,
                                checkpoint.id,
                                &checkpoint.checkpoint_kind,
                                &reservation.provider_kind,
                                &reservation.provider_model,
                                checkpoint.provider_response_id.as_deref(),
                                reservation_id,
                                protected_state,
                            )
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let outcome = tx
                                .query::<AiRunAttemptOutcomeRecord>()
                                .filter(AiRunAttemptOutcomeRecordWhereInput {
                                    attempt_id: Some(UuidFilter {
                                        eq: Some(checkpoint.attempt_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_one()
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if checkpoint.run_id != run.id
                                || checkpoint.lease_generation != run.lease_generation
                                || checkpoint.checkpoint_kind != "approval_wait_parked"
                                || checkpoint.assistant_message_id.is_some()
                                || checkpoint.provider_response_id != call.provider_response_id
                                || checkpoint.budget_reservation_id != call.budget_reservation_id
                                || checkpoint.checkpoint_hash != expected_hash
                                || reservation.run_id != run.id
                                || reservation.attempt_id != checkpoint.attempt_id
                                || reservation.lease_generation != checkpoint.lease_generation
                                || reservation.state != "committed"
                                || outcome.run_id != run.id
                                || outcome.attempt_id != checkpoint.attempt_id
                                || outcome.lease_generation != checkpoint.lease_generation
                                || outcome.final_state != AiRunState::WaitingApproval.as_str()
                                || outcome.outcome_code != "approval_wait_parked"
                                || outcome.provider_response_id != checkpoint.provider_response_id
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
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
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let binding = &bindings[0];
                            if binding.state != crate::AiProviderSessionState::ParkedWait.as_str()
                                || binding.parked_wait_kind.as_deref() != Some("approval")
                                || binding.parked_wait_id != Some(approval.id)
                                || binding.claimed_run_id != Some(run.id)
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            if binding.parked_confirmed_at.is_none() {
                                // Confirmation is repairable only while the
                                // exact lease-free wait graph remains current.
                                // Leave the approved row eligible so provider
                                // maintenance can confirm that graph before a
                                // fresh run attempt is claimed.
                                return Ok(ApprovedHandoff::Skip);
                            }
                            if binding.parked_checkpoint_id != Some(checkpoint.id)
                                || binding.parked_checkpoint_fingerprint.as_deref()
                                    != Some(checkpoint.checkpoint_hash.as_str())
                                || binding
                                    .parked_expires_at
                                    .is_none_or(|expires_at| expires_at <= now.unix_timestamp())
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                        }
                        if let Some(candidate) = tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
                            .await.map_err(OrmPublicError::from)?
                        {
                            if !parked_wait || candidate.final_approval_id != Some(approval.id)
                                || candidate.binding_hash != approval.binding_hash
                                || candidate.preview_hash != approval.action_preview_hash
                            { return Err(OrmPublicError::new(OrmErrorCode::Conflict)); }
                            let reservation = tx.find_by_id::<AiBudgetReservationRecord>(
                                &call.budget_reservation_id.ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?)
                                .await.map_err(OrmPublicError::from)?.ok_or_else(OrmPublicError::not_found)?;
                            let source = native_checkpoints::source(tx, &candidate, &reservation,
                                call.provider_response_id.as_deref()).await?;
                            if source.lease_generation != run.lease_generation || source.run_id != run.id
                                || reservation.session_id != run.session_id
                            { return Err(OrmPublicError::new(OrmErrorCode::Conflict)); }
                            native_checkpoints::cohort(tx, native_checkpoints::NativeTurn {
                                run_id: run.id, attempt_id: source.attempt_id, generation: source.lease_generation,
                                response_id: source.provider_response_id.as_deref().ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?,
                                budget: &reservation,
                            }, &candidate, native_checkpoints::PendingPhase::Waiting, None).await?;
                        }
                            Ok(ApprovedHandoff::Proceed {
                                call: Box::new(call),
                                run: Box::new(run),
                                parked_wait,
                            })
                        })
                        .await;
                        let (call, run, parked_wait) = match validated {
                            Ok(ApprovedHandoff::Proceed {
                                call,
                                run,
                                parked_wait,
                            }) => (*call, *run, parked_wait),
                            Ok(ApprovedHandoff::Skip) => continue,
                            Ok(ApprovedHandoff::Expire(reason)) => {
                                crate::orm_support::heap_future(|| {
                                    expire_unclaimable_approval(tx, &approval, &worker_id, reason)
                                })
                                .await?;
                                continue;
                            }
                            Err(error)
                                if matches!(
                                    error.code,
                                    OrmErrorCode::InternalError | OrmErrorCode::Conflict
                                ) =>
                            {
                                // One malformed approved row must not fail every
                                // later approved claim. It is expired, so it can
                                // never be consumed, and audited.
                                crate::orm_support::heap_future(|| {
                                    expire_unclaimable_approval(
                                        tx,
                                        &approval,
                                        &worker_id,
                                        "approval_handoff_invalid",
                                    )
                                })
                                .await?;
                                continue;
                            }
                            Err(error) => return Err(error),
                        };
                        let expiry = now
                            .checked_add(limits.lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let resumed_attempt = if parked_wait {
                            let generation = run
                                .lease_generation
                                .checked_add(1)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let attempt = crate::orm_support::heap_future(|| {
                                tx.insert::<AiRunAttemptRecord>(CreateAiRunAttemptRecordInput {
                                    run_id: run.id,
                                    lease_generation: generation,
                                    worker_id: worker_id.clone(),
                                    claimed_at: now.unix_timestamp(),
                                    finished_at: None,
                                    provider_response_id: None,
                                    outcome_code: None,
                                })
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            let call_update = crate::orm_support::heap_future(|| {
                                tx.compare_and_swap::<AiToolCallRecord>(
                                    &call.id,
                                    call.row_version,
                                    AiToolCallRecordWhereInput::default(),
                                    UpdateAiToolCallRecordInput {
                                        lease_generation: Some(generation),
                                        ..Default::default()
                                    },
                                )
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            let step = crate::orm_support::heap_future(|| {
                                tx.find_by_id::<AiRunStepRecord>(&call.id)
                            })
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if step.run_id != run.id
                                || step.lease_generation != run.lease_generation
                                || step.state != "running"
                                || step.finished_at.is_some()
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let step_update = crate::orm_support::heap_future(|| {
                                tx.compare_and_swap::<AiRunStepRecord>(
                                    &step.id,
                                    step.row_version,
                                    AiRunStepRecordWhereInput::default(),
                                    UpdateAiRunStepRecordInput {
                                        lease_generation: Some(generation),
                                        ..Default::default()
                                    },
                                )
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            if !matches!(step_update, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            Some((attempt.id, generation))
                        } else {
                            None
                        };
                        let approval_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiApprovalRecord>(
                                &approval.id,
                                approval.row_version,
                                AiApprovalRecordWhereInput::default(),
                                UpdateAiApprovalRecordInput {
                                    state: Some("resume_claimed".to_owned()),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(approval_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let outcome = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(AiRunState::WaitingApproval.as_str()),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (run.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::WaitingTool.as_str().to_owned()),
                                    attempt_id: resumed_attempt
                                        .map(|(attempt_id, _)| Some(attempt_id)),
                                    lease_generation: resumed_attempt
                                        .map(|(_, generation)| generation),
                                    lease_owner: Some(Some(worker_id.clone())),
                                    recovery_epoch_id: Some(Some(epoch)),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some("approval_resume_claimed".to_owned())),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        let updated = match outcome {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: "ai_worker".to_owned(),
                            actor_subject: worker_id.clone(),
                            action: "ai.run.approval_resume_claimed".to_owned(),
                            resource_kind: "ai_run".to_owned(),
                            resource_reference: run.id.to_string(),
                            outcome: "allowed".to_owned(),
                            reason_code: "approved_wait_handoff".to_owned(),
                            correlation_id: approval.id.to_string(),
                            causation_id: Some(call.id.to_string()),
                            policy_version: Some(approval.policy_version),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        return Ok(Some(AiApprovedRunClaim {
                            approval_id: AiApprovalId(approval.id),
                            tool_call_id: AiToolCallId(call.id),
                            lease: lease_from_record(&updated)?,
                        }));
                    }
                    Ok(None)
                })
            })
            .await
    }
}

/// Read-only validation result for one approved approval handoff.
enum ApprovedHandoff {
    /// The exact wait graph is current and may be claimed.
    Proceed {
        call: Box<AiToolCallRecord>,
        run: Box<AiRunRecord>,
        parked_wait: bool,
    },
    /// The graph is repairable by other maintenance; leave it eligible.
    Skip,
    /// The approval can never be consumed; expire it with this safe reason.
    Expire(&'static str),
}
