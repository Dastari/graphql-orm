use crate::orm_read_bounds::InternalReadBound as _;
use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use crate::orm_runs::native_checkpoints::NativeCheckError;
use crate::orm_runs::{
    PreparedApprovalWaitOutcome, PreparedApprovalWaitReconciliation, recovery_filtering_excluded,
    retry_transaction, validate_worker_id,
};
use crate::orm_support::{
    content_context, map_orm, map_transaction, principal_identity, record_scope,
    reference_principal_kind, session_is_deleting,
};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunRecordWhereInput, AiRunStepRecord,
    AiSessionRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{
    AiApprovalId, AiApprovalState, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiError, AiOrmBackend, AiRunId, AiScope, AiSessionId, OrmAiRunService,
};

use super::binding::{canonical_second, parse_state};
use super::map_protection;
use super::wait_policy::{
    AiApprovalWaitPolicyContext, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiApprovalWaitReconciliationReport,
};
use super::wait_snapshot::{
    ApprovalWaitReportKind, ApprovalWaitSnapshot, approval_wait_cutoff_reached,
    approval_wait_linkage_is_valid, delegated_wait_outcome, wait_cancellation,
};

/// ORM-backed bounded reconciler for live runs parked on approval.
///
/// The worker rehydrates the current principal and current deployment wait
/// policy before retaining a pending or approved wait. It can only leave the
/// wait parked, cancel it, or close malformed linkage as `RecoveryRequired`.
/// It never claims, consumes, resumes, or executes an approval.
#[derive(Clone)]
pub struct OrmAiApprovalWaitReconciliationService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    pub(super) host_database: Database<AiOrmBackend>,
    run_service: OrmAiRunService,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    wait_policy: Arc<dyn AiApprovalWaitReconciliationPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    clock: Arc<dyn Clock>,
    pub(super) limits: AiApprovalWaitReconciliationLimits,
    pub(super) scan_cursor: Arc<std::sync::Mutex<Option<String>>>,
}

impl OrmAiApprovalWaitReconciliationService {
    /// Creates a fail-closed live approval-wait reconciler.
    pub fn new(
        database: Database<AiOrmBackend>,
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        wait_policy: Arc<dyn AiApprovalWaitReconciliationPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            wait_policy,
            protection_policy,
            content_protector,
            clock,
            limits: AiApprovalWaitReconciliationLimits::default(),
            scan_cursor: Arc::default(),
        }
    }

    /// Overrides deployment-owned hard limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiApprovalWaitReconciliationLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the ORM database handle for host schema wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// Reconciles one bounded window of live `WaitingApproval` runs.
    ///
    /// Run this pass before generic expired-lease recovery. Restored waits are
    /// deliberately excluded because restore reconciliation already closes
    /// them as `RecoveryRequired`.
    ///
    /// A wait of a session that is being deleted is closed even when its
    /// principal or protection policy can no longer be resolved, so that
    /// retention can purge the session. Its approval expires unused, and only
    /// the content-free terminal event is written. Any other wait whose
    /// principal cannot be resolved is left as it is.
    ///
    /// A linked row that is not found closes a wait for recovery only when
    /// nothing can be filtering this worker's reads: no row policy on the
    /// database handle and, on PostgreSQL, no row-level security active for
    /// its role. Otherwise, and always on SQL Server, the wait is skipped.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid input, a failed candidate scan, or a
    /// failed durable progress stamp (after processing the other candidates).
    /// Candidate authority, protection, policy and state failures are counted
    /// as skipped; individual CAS races are counted separately.
    pub async fn reconcile_waits(
        &self,
        worker_id: &str,
    ) -> Result<AiApprovalWaitReconciliationReport, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let candidates = self.load_candidates().await?;
        let mut report = AiApprovalWaitReconciliationReport::default();
        let mut stamp_error = None;
        // Whether a row that was not found certainly does not exist. Decided
        // for the first missing row of the pass and kept for the rest.
        let mut filtering_excluded = None;
        for run in candidates {
            let id = run.id;
            let version = run.row_version;
            let state = run.state.clone();
            let active_lease = run.lease_owner.is_some()
                && run
                    .lease_expires_at
                    .is_some_and(|expiry| expiry > now.unix_timestamp());
            let result: Result<(), AiError> = async {
                let snapshot = self.load_snapshot(run).await?;
                let session = snapshot
                    .session
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?;
                // A session that is being deleted never becomes active again,
                // so its wait can only close. That needs no current authority
                // (or even a decodable stored principal reference): the
                // approval expires, and nothing is granted or disclosed.
                let deleting = session_is_deleting(session);
                let reference: Option<PrincipalReference> =
                    match serde_json::from_value(snapshot.run.principal_reference.clone()) {
                        Ok(reference) => Some(reference),
                        Err(_) if deleting => None,
                        Err(_) => return Err(AiError::PersistenceFailed),
                    };
                // A legacy run whose stored reference is delegated or sessionless
                // is closed without resolving it: resolution would yield the user
                // session behind it. No host policy, protection or wait-policy
                // callback runs for it.
                let delegated = reference
                    .as_ref()
                    .is_some_and(crate::principal_projection::is_delegated_reference);
                let resolved = match reference.as_ref() {
                    Some(reference) if !delegated => match self.resolve_current(reference).await {
                        Ok(resolved) => Some(resolved),
                        Err(_) if deleting => None,
                        Err(error) => return Err(error),
                    },
                    _ => None,
                };
                let (owner_kind, owner_subject) = match resolved.as_ref() {
                    Some(resolved) => principal_identity(resolved.principal()),
                    None => match reference.as_ref() {
                        Some(reference) => (
                            reference_principal_kind(reference),
                            reference.subject.as_str(),
                        ),
                        None => (
                            session.owner_principal_kind.clone(),
                            session.owner_subject.as_str(),
                        ),
                    },
                };
                if session.id != snapshot.run.session_id
                    || session.owner_principal_kind != owner_kind
                    || session.owner_subject != owner_subject
                    || (reference.is_none()
                        && snapshot
                            .approval
                            .as_ref()
                            .is_some_and(|approval| approval.principal_subject != owner_subject))
                {
                    return Err(AiError::PersistenceFailed);
                }
                let scope = record_scope(session);
                let protection = match resolved.as_ref() {
                    Some(resolved) => {
                        match self
                            .current_protection_policy(resolved.principal(), &scope)
                            .await
                        {
                            Ok(policy) => Some(policy),
                            Err(_) if deleting => None,
                            Err(error) => return Err(error),
                        }
                    }
                    None => None,
                };
                let linkage_valid = approval_wait_linkage_is_valid(&snapshot, reference.as_ref());
                if !linkage_valid && snapshot.linked_row_missing {
                    let excluded = match filtering_excluded {
                        Some(excluded) => excluded,
                        None => {
                            let excluded = recovery_filtering_excluded(&self.host_database).await;
                            *filtering_excluded.insert(excluded)
                        }
                    };
                    if !excluded {
                        return Err(AiError::PersistenceFailed);
                    }
                }
                let approval_state = snapshot
                    .approval
                    .as_ref()
                    .and_then(|approval| parse_state(&approval.state).ok());

                let (outcome, outcome_code, policy_version, report_kind) = if !delegated {
                    if !linkage_valid || approval_state.is_none() {
                        (
                            PreparedApprovalWaitOutcome::RecoveryRequired {
                                approval_id: snapshot.approval.as_ref().map(|approval| approval.id),
                                tool_call_id: snapshot.call.as_ref().map(|call| call.id),
                            },
                            "approval_wait_linkage_invalid",
                            None,
                            ApprovalWaitReportKind::RecoveryRequired,
                        )
                    } else {
                        let approval = snapshot
                            .approval
                            .as_ref()
                            .expect("valid approval linkage has an approval");
                        let state = approval_state.unwrap_or(AiApprovalState::Consumed);
                        let (reason, call_state, next_approval_state, policy_version, report_kind) =
                            match state {
                                AiApprovalState::Denied => (
                                    "approval_denied",
                                    "approval_denied",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::Denied,
                                ),
                                AiApprovalState::Revoked => (
                                    "approval_revoked",
                                    "approval_revoked",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::Revoked,
                                ),
                                AiApprovalState::Expired => (
                                    "approval_expired",
                                    "approval_expired",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::Expired,
                                ),
                                AiApprovalState::Pending | AiApprovalState::Approved
                                    if session.state != "active"
                                        || session.deleted_at.is_some() =>
                                {
                                    (
                                        "approval_wait_session_unavailable",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        None,
                                        ApprovalWaitReportKind::Expired,
                                    )
                                }
                                AiApprovalState::Pending | AiApprovalState::Approved
                                    if approval.expires_at <= now.unix_timestamp() =>
                                {
                                    (
                                        "approval_expired",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        None,
                                        ApprovalWaitReportKind::Expired,
                                    )
                                }
                                AiApprovalState::Pending | AiApprovalState::Approved
                                    if approval_wait_cutoff_reached(
                                        approval.created_at,
                                        now,
                                        self.limits.maximum_pending_duration,
                                    ) =>
                                {
                                    (
                                        "approval_wait_cutoff",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        None,
                                        ApprovalWaitReportKind::Expired,
                                    )
                                }
                                AiApprovalState::Pending | AiApprovalState::Approved => {
                                    let context = AiApprovalWaitPolicyContext {
                                        scope: scope.clone(),
                                        session_id: AiSessionId(session.id),
                                        run_id: AiRunId(snapshot.run.id),
                                        approval_id: AiApprovalId(approval.id),
                                        approval_state: state,
                                    };
                                    let resolved =
                                        resolved.as_ref().ok_or(AiError::ReauthorizationFailed)?;
                                    let decision = self
                                        .wait_policy
                                        .evaluate_wait(resolved.principal(), &context)
                                        .await?;
                                    if decision.may_continue() {
                                        report.still_waiting += 1;
                                        return Ok(());
                                    }
                                    (
                                        "approval_wait_policy_cancelled",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        Some(decision.policy_version().to_owned()),
                                        ApprovalWaitReportKind::Policy,
                                    )
                                }
                                AiApprovalState::ResumeClaimed | AiApprovalState::Consumed => (
                                    "approval_wait_linkage_invalid",
                                    "approval_expired",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::RecoveryRequired,
                                ),
                            };
                        if report_kind == ApprovalWaitReportKind::RecoveryRequired {
                            (
                                PreparedApprovalWaitOutcome::RecoveryRequired {
                                    approval_id: Some(approval.id),
                                    tool_call_id: snapshot.call.as_ref().map(|call| call.id),
                                },
                                reason,
                                policy_version,
                                report_kind,
                            )
                        } else {
                            (
                                PreparedApprovalWaitOutcome::Cancelled(Box::new(
                                    wait_cancellation(&snapshot, next_approval_state, call_state),
                                )),
                                reason,
                                policy_version,
                                report_kind,
                            )
                        }
                    }
                } else {
                    delegated_wait_outcome(&snapshot, linkage_valid, approval_state)
                };

                let event_id = Uuid::new_v4();
                let protected_event = match protection.as_ref() {
                Some(protection) => match
                    self.protect_event(
                        protection,
                        event_id,
                        &scope,
                        serde_json::json!({
                            "runId": snapshot.run.id,
                            "approvalId": snapshot.approval.as_ref().map(|approval| approval.id),
                            "toolCallId": snapshot.call.as_ref().map(|call| call.id),
                            "outcomeCode": outcome_code
                        }),
                    )
                    .await
                {
                    Ok(event) => Some(event),
                    Err(_) if deleting => None,
                    Err(error) => return Err(error),
                },
                None => None,
            };
                let prepared = PreparedApprovalWaitReconciliation {
                    expected_run: snapshot.run,
                    expected_owner_principal_kind: owner_kind,
                    expected_owner_subject: owner_subject.to_owned(),
                    expected_scope_kind: scope.kind,
                    expected_scope_id: scope.id,
                    expected_tenant_id: scope.tenant_id,
                    requires_deleting_session: !delegated && protected_event.is_none(),
                    outcome,
                    outcome_code: outcome_code.to_owned(),
                    policy_version,
                    event_id,
                    protected_event,
                    worker_id: worker_id.to_owned(),
                    missing_row_is_defect: filtering_excluded.unwrap_or(false),
                };
                match self.run_service.reconcile_approval_wait(prepared).await {
                    Ok(()) => report.record(report_kind),
                    Err(AiError::Conflict) => report.raced += 1,
                    Err(error) => return Err(error),
                }
                Ok(())
            }
            .await;
            if result.is_ok() {
                continue;
            }
            report.skipped += 1;
            // Live workers retain their original CAS fence, even on resolution failure.
            if active_lease {
                continue;
            }
            let stamp = retry_transaction(self.run_service.maximum_transaction_retries(), || {
                let state = state.clone();
                self.database
                    .transaction(TransactionMode::StateMachine, move |tx| {
                        Box::pin(async move {
                            crate::orm_runs::stamp_run_recovery_progress(
                                tx,
                                id,
                                version,
                                &state,
                                now.unix_timestamp(),
                            )
                            .await
                        })
                    })
            })
            .await;
            if let Err(error) = stamp {
                stamp_error.get_or_insert_with(|| map_transaction(error));
            }
        }
        if let Some(error) = stamp_error {
            return Err(error);
        }
        Ok(report)
    }

    async fn load_candidates(&self) -> Result<Vec<AiRunRecord>, AiError> {
        let after = self
            .scan_cursor
            .lock()
            .map_err(|_| AiError::PersistenceFailed)?
            .clone();
        // Deployment-validated internal bounds must not inherit a client page
        // ceiling. Only this read's cloned handle changes; the host keeps its cap.
        let database = self.database.clone().with_pagination_config(
            graphql_orm::graphql::orm::PaginationConfig::explicit_only(
                self.limits.maximum_candidate_scan as i64,
            ),
        );
        let page = AiRunRecord::keyset_connection_page(
            &database,
            AiRunRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(crate::AiRunState::WaitingApproval.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            KeysetConnectionInput {
                after,
                first: Some(self.limits.maximum_candidate_scan as i64),
                ..Default::default()
            },
        )
        .await
        .map_err(map_orm)?;
        // Paging is read-only: valid waits and live lease fences must never be stamped.
        *self
            .scan_cursor
            .lock()
            .map_err(|_| AiError::PersistenceFailed)? = if page.page_info.has_next_page {
            page.page_info.end_cursor
        } else {
            None
        };
        Ok(page.edges.into_iter().map(|edge| edge.node).collect())
    }

    async fn load_snapshot(&self, run: AiRunRecord) -> Result<ApprovalWaitSnapshot, AiError> {
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&run.session_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let calls = tx
                        .query::<AiToolCallRecord>()
                        .filter(AiToolCallRecordWhereInput {
                            run_id: Some(UuidFilter {
                                eq: Some(run.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(4_097)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let latest_checkpoint = match run.latest_checkpoint_id {
                        Some(checkpoint_id) => tx
                            .query::<AiRunCheckpointRecord>()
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
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    // The staged call belongs to the generation that requested the
                    // approval. The run of a parked wait has a later one after
                    // claims that were given back unused.
                    let wait_generation = latest_checkpoint
                        .as_ref()
                        .filter(|latest| latest.checkpoint_kind == "approval_wait_parked")
                        .map_or(run.lease_generation, |parked| parked.lease_generation);
                    let waiting_calls = calls
                        .iter()
                        .filter(|call| {
                            call.lease_generation == wait_generation
                                && call.state == ToolCallState::WaitingApproval.as_str()
                        })
                        .collect::<Vec<_>>();
                    let call = (waiting_calls.len() == 1).then(|| waiting_calls[0].clone());
                    // Rows that another row names, or that a parked wait
                    // always has, and that were not found.
                    let mut linked_row_missing = waiting_calls.is_empty();
                    let native_candidate = match call.as_ref() {
                        Some(call) => tx
                            .find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let step = match call.as_ref() {
                        Some(call) => tx
                            .find_by_id::<AiRunStepRecord>(&call.id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    linked_row_missing |= call.is_some() && step.is_none();
                    let approval = match call.as_ref().and_then(|call| call.approval_id) {
                        Some(approval_id) => tx
                            .find_by_id::<AiApprovalRecord>(&approval_id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    linked_row_missing |= approval.is_none()
                        && call.as_ref().is_some_and(|call| call.approval_id.is_some());
                    linked_row_missing |=
                        run.latest_checkpoint_id.is_some() && latest_checkpoint.is_none();
                    let (checkpoint, parked_checkpoint, attempt_outcome) = match latest_checkpoint {
                        Some(latest) if latest.checkpoint_kind == "approval_wait_parked" => {
                            let candidates = tx
                                .query::<AiRunCheckpointRecord>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    run_id: Some(UuidFilter {
                                        eq: Some(run.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(4_097)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            let bounded_sources = candidates.len() < 4_097;
                            let source = candidates
                                .into_iter()
                                .filter(|candidate| {
                                    bounded_sources
                                        && match native_candidate.as_ref() {
                                            Some(native) => candidate.checkpoint_kind
                                                == crate::orm_runs::native_checkpoints::SOURCE_KIND
                                                && native.settled_checkpoint_id
                                                    == Some(candidate.id),
                                            None => {
                                                candidate.checkpoint_kind
                                                    == "provider_turn_persisted"
                                            }
                                        }
                                        && candidate.attempt_id == latest.attempt_id
                                        && candidate.lease_generation == latest.lease_generation
                                        && candidate.provider_response_id
                                            == latest.provider_response_id
                                        && candidate.budget_reservation_id
                                            == latest.budget_reservation_id
                                })
                                .collect::<Vec<_>>();
                            linked_row_missing |= bounded_sources && source.is_empty();
                            let source = (source.len() == 1).then(|| source[0].clone());
                            let outcome = tx
                                .query::<AiRunAttemptOutcomeRecord>()
                                .filter(AiRunAttemptOutcomeRecordWhereInput {
                                    attempt_id: Some(UuidFilter {
                                        eq: Some(latest.attempt_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_one()
                                .await
                                .map_err(OrmPublicError::from)?;
                            linked_row_missing |= outcome.is_none();
                            (source, Some(latest), outcome)
                        }
                        Some(latest) => (Some(latest), None, None),
                        None => (None, None, None),
                    };
                    let reservation = match checkpoint
                        .as_ref()
                        .and_then(|checkpoint| checkpoint.budget_reservation_id)
                    {
                        Some(reservation_id) => tx
                            .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    linked_row_missing |= reservation.is_none()
                        && checkpoint
                            .as_ref()
                            .is_some_and(|checkpoint| checkpoint.budget_reservation_id.is_some());
                    let native_linkage_valid =
                        match (&native_candidate, &checkpoint, &reservation, &approval) {
                            (
                                Some(candidate),
                                Some(checkpoint),
                                Some(reservation),
                                Some(approval),
                            ) => {
                                match crate::orm_runs::native_checkpoints::waiting(
                                    tx,
                                    candidate,
                                    checkpoint,
                                    reservation,
                                    approval,
                                )
                                .await
                                {
                                    Ok(()) => true,
                                    Err(
                                        NativeCheckError::Incomplete | NativeCheckError::Missing,
                                    ) => {
                                        linked_row_missing = true;
                                        false
                                    }
                                    Err(error) => {
                                        let error = OrmPublicError::from(error);
                                        if error.code != OrmErrorCode::Conflict
                                            && error.code != OrmErrorCode::NotFound
                                        {
                                            return Err(error);
                                        }
                                        false
                                    }
                                }
                            }
                            _ => false,
                        };
                    Ok(ApprovalWaitSnapshot {
                        run,
                        session,
                        calls,
                        call,
                        step,
                        approval,
                        checkpoint,
                        parked_checkpoint,
                        attempt_outcome,
                        reservation,
                        native_candidate,
                        native_linkage_valid,
                        linked_row_missing,
                    })
                })
            })
            .await
            .map_err(map_transaction)
    }

    async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let checked_at = self.clock.now();
        if resolved.resolved_at() > checked_at
            || checked_at - resolved.resolved_at() > self.limits.maximum_principal_age
            || resolved.reference() != reference
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    async fn current_protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self.protection_policy.resolve(principal, scope).await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    async fn protect_event(
        &self,
        policy: &AiContentProtectionPolicy,
        event_id: Uuid,
        scope: &AiScope,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(
                policy,
                &content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    scope,
                ),
                value,
            )
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}
