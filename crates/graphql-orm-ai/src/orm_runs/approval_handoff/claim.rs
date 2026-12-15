//! Fenced claims of runs whose approval was granted.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, PaginationConfig, TransactionError, TransactionMode,
};
use time::OffsetDateTime;

use super::release::{APPROVAL_CLAIMED_CODE, latest_claim_was_released};
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::dependents::expire_unclaimable_approval;
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiApprovedRunClaim, OrmAiRunService, canonical_second, carried_effect_free_generation,
    coordinator_checkpoint_hash, exact_state, is_linked_row_not_visible, lease_from_record,
    missing_linked_row, native_checkpoints, recovery_filtering_excluded, validate_worker_id,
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
    /// the staged call and step. A claim whose lease ends before the approval
    /// is used is given back by [`Self::recover_expired_leases`], so this can
    /// return the same approval again. The completed source attempt and parked
    /// checkpoint remain immutable evidence; an unconfirmed graph stays
    /// unclaimed so maintenance can repair confirmation without replay.
    /// Expired approved rows encountered in the bounded window are atomically
    /// marked expired and audited so they cannot permanently block newer
    /// eligible approvals.
    /// The caller must rehydrate current principal/rules, rebuild the preview,
    /// consume the approval, and execute the ordinary resolver; this claim
    /// authorizes none of those actions.
    ///
    /// An approval whose stored wait is malformed is expired and audited. A
    /// linked row that is not found counts as malformed only when nothing can
    /// be filtering this worker's reads: no row policy on the database handle
    /// and, on PostgreSQL, no row-level security active for its role.
    /// Otherwise, and always on SQL Server, the approval stays approved until
    /// it expires, and the scan goes on to the next one.
    ///
    /// Every call first examines the oldest approvals, up to
    /// `maximum_candidate_scan`. If it can claim none of them, it examines at
    /// most three more windows behind them, starting where the previous call on
    /// this service or a clone of it stopped. So approvals that cannot be
    /// claimed delay the ones behind them by some calls, but never block them.
    /// Keep one service per worker process instead of one per call.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, an invalid durable lease,
    /// lease-time overflow, or persistence failure, and when no approval was
    /// claimed and a linked row of at least one could not be read.
    pub async fn claim_next_approved(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiApprovedRunClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        // Whether a row that was not found certainly does not exist. Decided
        // for the first missing row, outside the transaction.
        let mut filtering_excluded = None;
        let window = self.limits.maximum_candidate_scan;

        // The oldest approvals come first in every call.
        let head = self
            .claim_approved_page(worker_id, now, 0, &mut filtering_excluded)
            .await?;
        let mut unreadable = head.unreadable;
        let mut sweep = self.approved_sweep();
        // Approvals that left the front moved every later one forward.
        sweep.offset = sweep.offset.saturating_sub(head.read - head.kept);
        if let Some(claim) = head.claim {
            self.set_approved_sweep(sweep);
            return Ok(Some(claim));
        }
        // Approvals that cannot be claimed now keep their place, so the call
        // also looks behind them. It goes on where the last one stopped, and
        // starts over at the end.
        let mut more = head.read == window;
        sweep.offset = sweep.offset.max(head.kept);
        for _ in 0..APPROVED_SWEEP_PAGES {
            if !more {
                break;
            }
            let page = self
                .claim_approved_page(worker_id, now, sweep.offset, &mut filtering_excluded)
                .await?;
            unreadable |= page.unreadable;
            sweep.offset = sweep.offset.saturating_add(page.kept);
            if let Some(claim) = page.claim {
                // Start over now and then, so that an older approval granted
                // behind the sweep does not wait for a busy queue to empty.
                sweep.claims += 1;
                if sweep.claims >= window {
                    sweep = ApprovedSweep::default();
                }
                self.set_approved_sweep(sweep);
                return Ok(Some(claim));
            }
            more = page.read == window;
        }
        if !more {
            sweep = ApprovedSweep::default();
        }
        self.set_approved_sweep(sweep);
        if unreadable {
            tracing::warn!(
                code = "approval_handoff_linked_row_unreadable",
                "AI approved run was not claimed because a linked row could not be read"
            );
            return Err(AiError::PersistenceFailed);
        }
        Ok(None)
    }

    fn approved_sweep(&self) -> ApprovedSweep {
        *self
            .approved_sweep
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_approved_sweep(&self, sweep: ApprovedSweep) {
        *self
            .approved_sweep
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sweep;
    }

    /// Examines one window of approved rows in its own transaction.
    async fn claim_approved_page(
        &self,
        worker_id: &str,
        now: OffsetDateTime,
        offset: usize,
        filtering_excluded: &mut Option<bool>,
    ) -> Result<ApprovedPage, AiError> {
        let mut retry = 0;
        loop {
            let excluded = *filtering_excluded;
            match crate::orm_support::heap_future(|| {
                self.claim_approved_once(worker_id.to_owned(), now, offset, excluded)
            })
            .await
            {
                Ok(page) => return Ok(page),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    retry += 1;
                    tokio::task::yield_now().await;
                }
                Err(error)
                    if filtering_excluded.is_none()
                        && is_linked_row_not_visible(error.public_error()) =>
                {
                    *filtering_excluded = Some(recovery_filtering_excluded(self.database()).await);
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "approved run claims preserve ORM failure classification across a fenced retry"
    )]
    async fn claim_approved_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
        offset: usize,
        filtering_excluded: Option<bool>,
    ) -> Result<ApprovedPage, TransactionError> {
        let database = self.database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let epoch = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let skip = i64::try_from(offset)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    // Oldest first, then by ID as the backend orders it. A row
                    // policy is applied before the offset and the limit.
                    let approvals = tx
                        .query::<AiApprovalRecord>()
                        .filter(AiApprovalRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("approved".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .offset(skip)
                        .internal_limit(limits.maximum_candidate_scan as i64)
                        .with_max_scanned_rows(
                            PaginationConfig::DEFAULT_MAX_SCANNED_ROWS.saturating_add(skip),
                        )
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;

                    let missing = || missing_linked_row(filtering_excluded == Some(true));
                    let native_error = |error| match error {
                        native_checkpoints::NativeCheckError::Incomplete
                        | native_checkpoints::NativeCheckError::Missing => missing(),
                        error => OrmPublicError::from(error),
                    };
                    let mut page = ApprovedPage {
                        read: approvals.len(),
                        ..Default::default()
                    };
                    for (index, approval) in approvals.into_iter().enumerate() {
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
                            .ok_or_else(missing)?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&call.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(missing)?;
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
                                        .ok_or_else(missing)?,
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
                        // The staged call belongs to the generation that
                        // requested the approval. The run of a parked wait has
                        // a later one only after claims that were given back.
                        let wait_generation = parked_checkpoint
                            .as_ref()
                            .map_or(run.lease_generation, |parked| parked.lease_generation);
                        if call.lease_generation != wait_generation
                            || wait_generation > run.lease_generation
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        if wait_generation < run.lease_generation
                            && !latest_claim_was_released(tx, &run).await?
                        {
                            return Err(missing());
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
                                .ok_or_else(missing)?;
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
                                .ok_or_else(missing)?;
                            if checkpoint.run_id != run.id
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
                            if bindings.is_empty() {
                                return Err(missing());
                            }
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
                                .await.map_err(OrmPublicError::from)?.ok_or_else(missing)?;
                            let source = native_checkpoints::source(tx, &candidate, &reservation,
                                call.provider_response_id.as_deref()).await.map_err(native_error)?;
                            if source.lease_generation != wait_generation || source.run_id != run.id
                                || reservation.session_id != run.session_id
                            { return Err(OrmPublicError::new(OrmErrorCode::Conflict)); }
                            native_checkpoints::cohort(tx, native_checkpoints::NativeTurn {
                                run_id: run.id, attempt_id: source.attempt_id, generation: source.lease_generation,
                                response_id: source.provider_response_id.as_deref().ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?,
                                budget: &reservation,
                            }, &candidate, native_checkpoints::PendingPhase::Waiting, None).await.map_err(native_error)?;
                        }
                        let step = if parked_wait {
                            let step = tx
                                .find_by_id::<AiRunStepRecord>(&call.id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(missing)?;
                            if step.run_id != run.id
                                || step.lease_generation != wait_generation
                                || step.state != "running"
                                || step.finished_at.is_some()
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            Some(Box::new(step))
                        } else {
                            None
                        };
                            Ok(ApprovedHandoff::Proceed {
                                call: Box::new(call),
                                run: Box::new(run),
                                parked_step: step,
                            })
                        })
                        .await;
                        let (call, run, parked_step) = match validated {
                            Ok(ApprovedHandoff::Proceed {
                                call,
                                run,
                                parked_step,
                            }) => (*call, *run, parked_step),
                            Ok(ApprovedHandoff::Skip) => {
                                page.kept += 1;
                                continue;
                            }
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
                            Err(error)
                                if filtering_excluded.is_some()
                                    && is_linked_row_not_visible(&error) =>
                            {
                                // Nothing was written for this approval.
                                page.unreadable = true;
                                page.kept += 1;
                                continue;
                            }
                            Err(error) => return Err(error),
                        };
                        let expiry = now
                            .checked_add(limits.lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let resumed_attempt = if let Some(step) = parked_step {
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
                                    effect_free_generation: resumed_attempt.and_then(
                                        |(_, generation)| {
                                            carried_effect_free_generation(&run, generation)
                                        },
                                    ),
                                    lease_owner: Some(Some(worker_id.clone())),
                                    recovery_epoch_id: Some(Some(epoch)),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some(APPROVAL_CLAIMED_CODE.to_owned())),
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
                        // The rows behind the claimed one were not examined.
                        page.read = index + 1;
                        page.claim = Some(AiApprovedRunClaim {
                            approval_id: AiApprovalId(approval.id),
                            tool_call_id: AiToolCallId(call.id),
                            lease: lease_from_record(&updated)?,
                        });
                        return Ok(page);
                    }
                    Ok(page)
                })
            })
            .await
    }
}

/// Windows one call examines behind the first one.
const APPROVED_SWEEP_PAGES: usize = 3;

/// How far the claims of one service have looked past approvals that cannot be
/// claimed now. Process-local: after a restart the sweep starts at the front.
///
/// An approval that leaves the queue before `offset` can shift one past the
/// sweep. The next sweep finds it, and only older approvals can do that.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::orm_runs) struct ApprovedSweep {
    /// Approved rows in front of the next window.
    offset: usize,
    /// Claims made by this sweep.
    claims: usize,
}

/// What the scan of one window of approved rows did.
#[derive(Default)]
struct ApprovedPage {
    claim: Option<AiApprovedRunClaim>,
    /// Rows examined.
    read: usize,
    /// Examined rows that are still approved.
    kept: usize,
    /// Whether a linked row of an approval was not found while a policy may
    /// be hiding it.
    unreadable: bool,
}

/// Read-only validation result for one approved approval handoff.
enum ApprovedHandoff {
    /// The exact wait graph is current and may be claimed.
    Proceed {
        call: Box<AiToolCallRecord>,
        run: Box<AiRunRecord>,
        /// The running step of a parked wait, which the claim refences.
        parked_step: Option<Box<AiRunStepRecord>>,
    },
    /// The graph is repairable by other maintenance; leave it eligible.
    Skip,
    /// The approval can never be consumed; expire it with this safe reason.
    Expire(&'static str),
}
