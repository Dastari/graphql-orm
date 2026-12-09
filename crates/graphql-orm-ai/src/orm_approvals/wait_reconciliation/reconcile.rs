use agql_auth::PrincipalReference;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::super::support::{canonical_second, parse_state};
use super::super::types::{AiApprovalWaitPolicyContext, AiApprovalWaitReconciliationReport};
use super::super::wait_linkage::{
    ApprovalWaitReportKind, approval_wait_cutoff_reached, approval_wait_linkage_is_valid,
    delegated_wait_outcome, wait_cancellation,
};
use super::OrmAiApprovalWaitReconciliationService;
use crate::orm_runs::{
    PreparedApprovalWaitOutcome, PreparedApprovalWaitReconciliation, retry_transaction,
    validate_worker_id,
};
use crate::orm_support::{map_transaction, principal_identity, record_scope};
use crate::{AiApprovalId, AiApprovalState, AiError, AiRunId, AiSessionId};

impl OrmAiApprovalWaitReconciliationService {
    /// Reconciles one bounded window of live `WaitingApproval` runs.
    ///
    /// Run this pass before generic expired-lease recovery. Restored waits are
    /// deliberately excluded because restore reconciliation already closes
    /// them as `RecoveryRequired`.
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
                let reference: PrincipalReference =
                    serde_json::from_value(snapshot.run.principal_reference.clone())
                        .map_err(|_| AiError::PersistenceFailed)?;
                // A legacy run whose stored reference is delegated or sessionless
                // is closed without resolving it: resolution would yield the user
                // session behind it. No host policy, protection or wait-policy
                // callback runs for it.
                let resolved = if crate::principal_projection::is_delegated_reference(&reference) {
                    None
                } else {
                    Some(self.resolve_current(&reference).await?)
                };
                let (owner_kind, owner_subject) = match resolved.as_ref() {
                    Some(resolved) => principal_identity(resolved.principal()),
                    None => ("user".to_owned(), reference.subject.as_str()),
                };
                if session.id != snapshot.run.session_id
                    || session.owner_principal_kind != owner_kind
                    || session.owner_subject != owner_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                let scope = record_scope(session);
                let protection = match resolved.as_ref() {
                    Some(resolved) => Some(
                        self.current_protection_policy(resolved.principal(), &scope)
                            .await?,
                    ),
                    None => None,
                };
                let linkage_valid = approval_wait_linkage_is_valid(&snapshot, &reference);
                let approval_state = snapshot
                    .approval
                    .as_ref()
                    .and_then(|approval| parse_state(&approval.state).ok());

                let (outcome, outcome_code, policy_version, report_kind) = if let Some(resolved) =
                    resolved.as_ref()
                {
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
                    Some(protection) => Some(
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
                        .await?,
                    ),
                    None => None,
                };
                let prepared = PreparedApprovalWaitReconciliation {
                    expected_run: snapshot.run,
                    expected_owner_principal_kind: owner_kind,
                    expected_owner_subject: owner_subject.to_owned(),
                    expected_scope_kind: scope.kind,
                    expected_scope_id: scope.id,
                    expected_tenant_id: scope.tenant_id,
                    outcome,
                    outcome_code: outcome_code.to_owned(),
                    policy_version,
                    event_id,
                    protected_event,
                    worker_id: worker_id.to_owned(),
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
}
