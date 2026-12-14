use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, OrderDirection};

use super::types::{AiRuntimeClosureCounts, bound_reached, bounded_limit};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    MissingToolStepPolicy, append_attempt_outcome, append_terminal_run_event_with_step_policy,
    exact_state, lease_from_record,
};
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiEgressConsentRecord,
    AiEgressConsentRecordOrderByInput, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunRecord, CreateAiAuditEventRecordInput,
    UpdateAiApprovalRecordInput, UpdateAiEgressConsentRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRestoreCollectorLimits, AiRunState};

const RECOVERY_ACTOR_KIND: &str = "ai_runtime_recovery";
const RECOVERY_ACTOR_SUBJECT: &str = "runtime-recovery";

/// Approval states that still carry reusable authority.
const REUSABLE_APPROVAL_STATES: [&str; 3] = ["pending", "approved", "resume_claimed"];

/// Non-terminal run states a restore closes. `RecoveryRequired` is already
/// closed and is left unchanged.
const RESTORE_CLOSED_RUN_STATES: [AiRunState; 9] = [
    AiRunState::Queued,
    AiRunState::Leased,
    AiRunState::Running,
    AiRunState::RetryScheduled,
    AiRunState::WaitingApproval,
    AiRunState::WaitingTool,
    AiRunState::WaitingReauth,
    AiRunState::WaitingProvider,
    AiRunState::WaitingSubscription,
];

/// Background submission states that still expect a provider response.
const OPEN_SUBMISSION_STATES: [&str; 3] = ["prepared", "waiting_provider", "reconciling"];

/// Error code of every run and background submission a restore closes.
const RESTORE_RECOVERY_REQUIRED: &str = "restore_recovery_required";

pub(super) async fn expire_reusable_approvals(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    maximum: usize,
    counts: &mut AiRuntimeClosureCounts,
) -> Result<(), OrmPublicError> {
    for state in REUSABLE_APPROVAL_STATES {
        let approvals = tx
            .query::<AiApprovalRecord>()
            .filter(approval_state(state))
            .internal_limit(bounded_limit(maximum))
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if approvals.len() > maximum {
            return Err(bound_reached());
        }
        for approval in approvals {
            let outcome = tx
                .compare_and_swap::<AiApprovalRecord>(
                    &approval.id,
                    approval.row_version,
                    approval_state(state),
                    UpdateAiApprovalRecordInput {
                        state: Some("expired".to_owned()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
            if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                actor_principal_kind: RECOVERY_ACTOR_KIND.to_owned(),
                actor_subject: RECOVERY_ACTOR_SUBJECT.to_owned(),
                action: "ai.approval.expired".to_owned(),
                resource_kind: "ai_approval".to_owned(),
                resource_reference: approval.id.to_string(),
                outcome: "denied".to_owned(),
                reason_code: "approval_expired_by_runtime_recovery".to_owned(),
                correlation_id: approval.id.to_string(),
                causation_id: Some(approval.tool_call_id.to_string()),
                policy_version: Some(approval.policy_version),
            })
            .await
            .map_err(OrmPublicError::from)?;
            counts.approvals_expired = counts.approvals_expired.saturating_add(1);
        }
    }
    Ok(())
}

pub(super) async fn revoke_egress_consents(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    maximum: usize,
    now: i64,
    counts: &mut AiRuntimeClosureCounts,
) -> Result<(), OrmPublicError> {
    let consents = tx
        .query::<AiEgressConsentRecord>()
        .order_by(AiEgressConsentRecordOrderByInput {
            granted_at: Some(OrderDirection::Asc),
        })
        .internal_limit(bounded_limit(maximum))
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if consents.len() > maximum {
        return Err(bound_reached());
    }
    for consent in consents
        .into_iter()
        .filter(|consent| consent.revoked_at.is_none())
    {
        let outcome = tx
            .compare_and_swap::<AiEgressConsentRecord>(
                &consent.id,
                consent.row_version,
                Default::default(),
                UpdateAiEgressConsentRecordInput {
                    revoked_at: Some(Some(now.max(consent.granted_at))),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: RECOVERY_ACTOR_KIND.to_owned(),
            actor_subject: RECOVERY_ACTOR_SUBJECT.to_owned(),
            action: "ai.egress_consent.revoked".to_owned(),
            resource_kind: "ai_egress_consent".to_owned(),
            resource_reference: consent.id.to_string(),
            outcome: "denied".to_owned(),
            reason_code: "egress_consent_revoked_by_runtime_recovery".to_owned(),
            correlation_id: consent.id.to_string(),
            causation_id: None,
            policy_version: None,
        })
        .await
        .map_err(OrmPublicError::from)?;
        counts.egress_consents_revoked = counts.egress_consents_revoked.saturating_add(1);
    }
    Ok(())
}

/// Expires every lease that carries no recovery epoch, so a stale in-memory
/// fence fails and ordinary lease recovery reclassifies the run. A lease row
/// with no expiry is fenced at `now` too. Returns the number fenced.
pub(super) async fn fence_epochless_leases(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    maximum: usize,
    now: i64,
) -> Result<u64, OrmPublicError> {
    let mut candidates = Vec::new();
    for state in RESTORE_CLOSED_RUN_STATES {
        let mut runs = tx
            .query::<AiRunRecord>()
            .filter(exact_state(state.as_str()))
            .internal_limit(bounded_limit(maximum))
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        candidates.append(&mut runs);
        if candidates.len() > maximum {
            return Err(bound_reached());
        }
    }
    let mut fenced = 0_u64;
    for run in candidates {
        if run.recovery_epoch_id.is_some()
            || (run.lease_owner.is_none() && run.lease_expires_at.is_none())
        {
            continue;
        }
        let expires_at = run.lease_expires_at.map_or(now, |value| value.min(now));
        let outcome = tx
            .compare_and_swap::<AiRunRecord>(
                &run.id,
                run.row_version,
                exact_state(&run.state),
                UpdateAiRunRecordInput {
                    lease_expires_at: Some(Some(expires_at)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        fenced = fenced.saturating_add(1);
    }
    Ok(fenced)
}

/// Moves every non-terminal run to `RecoveryRequired` under a new lease
/// generation. Every candidate is read before any row changes.
pub(super) async fn close_restored_runs(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    maximum: usize,
    now: i64,
    counts: &mut AiRuntimeClosureCounts,
) -> Result<(), OrmPublicError> {
    let now_time = time::OffsetDateTime::from_unix_timestamp(now)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut candidates = Vec::new();
    for state in RESTORE_CLOSED_RUN_STATES {
        let mut runs = tx
            .query::<AiRunRecord>()
            .filter(exact_state(state.as_str()))
            .internal_limit(bounded_limit(maximum))
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        candidates.append(&mut runs);
        if candidates.len() > maximum {
            return Err(bound_reached());
        }
    }
    candidates.sort_by_key(|run| (run.created_at, run.id));
    for run in candidates {
        if run.lease_generation < 0 {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        let active_lease = lease_from_record(&run).ok();
        let generation = run
            .lease_generation
            .checked_add(1)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let outcome = tx
            .compare_and_swap::<AiRunRecord>(
                &run.id,
                run.row_version,
                exact_state(&run.state),
                UpdateAiRunRecordInput {
                    state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                    attempt_id: Some(None),
                    lease_owner: Some(None),
                    lease_generation: Some(generation),
                    lease_expires_at: Some(None),
                    lease_heartbeat_at: Some(None),
                    recovery_epoch_id: Some(None),
                    next_attempt_at: Some(None),
                    error_code: Some(Some(RESTORE_RECOVERY_REQUIRED.to_owned())),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        let ConditionalUpdateOutcome::Updated(updated) = outcome else {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        };
        if let Some(lease) = active_lease {
            append_attempt_outcome(
                tx,
                &lease,
                AiRunState::RecoveryRequired,
                RESTORE_RECOVERY_REQUIRED.to_owned(),
                None,
                now_time,
            )
            .await?;
        }
        append_terminal_run_event_with_step_policy(
            tx,
            &updated,
            AiRunState::RecoveryRequired,
            Some(RESTORE_RECOVERY_REQUIRED),
            now_time,
            MissingToolStepPolicy::SkipAndAudit {
                actor_principal_kind: RECOVERY_ACTOR_KIND,
                actor_subject: RECOVERY_ACTOR_SUBJECT,
                action: "ai.runtime_recovery.restore_tool_step_missing",
                reason_code: "restore_tool_step_missing",
            },
            false,
        )
        .await?;
        counts.runs_recovery_required = counts.runs_recovery_required.saturating_add(1);
    }
    Ok(())
}

/// Moves every open background submission to `recovery_required`.
///
/// A submission is bound to the attempt and lease generation of its run, and
/// [`close_restored_runs`] has just changed both. Left open, it could never be
/// claimed or expired again. The states alone select the rows, so this also
/// closes one whose run an earlier release closed without it.
pub(super) async fn close_restored_submissions(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    maximum: usize,
    counts: &mut AiRuntimeClosureCounts,
) -> Result<(), OrmPublicError> {
    let submissions = tx
        .query::<AiProviderBackgroundSubmissionRecord>()
        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
            state: Some(StringFilter {
                in_list: Some(OPEN_SUBMISSION_STATES.map(str::to_owned).to_vec()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(bounded_limit(maximum))
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if submissions.len() > maximum {
        return Err(bound_reached());
    }
    for submission in submissions {
        let outcome = tx
            .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                &submission.id,
                submission.row_version,
                Default::default(),
                UpdateAiProviderBackgroundSubmissionRecordInput {
                    state: Some("recovery_required".to_owned()),
                    safe_error_code: Some(Some(RESTORE_RECOVERY_REQUIRED.to_owned())),
                    reconciliation_owner: Some(None),
                    reconciliation_lease_expires_at: Some(None),
                    reconciliation_next_attempt_at: Some(None),
                    reconciliation_examine_after: Some(0),
                    reconciliation_failure_kinds: Some(0),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: RECOVERY_ACTOR_KIND.to_owned(),
            actor_subject: RECOVERY_ACTOR_SUBJECT.to_owned(),
            action: "ai.provider_background_submission.recovery_required".to_owned(),
            resource_kind: "ai_provider_background_submission".to_owned(),
            resource_reference: submission.id.to_string(),
            outcome: "recovery_required".to_owned(),
            reason_code: RESTORE_RECOVERY_REQUIRED.to_owned(),
            correlation_id: submission.id.to_string(),
            causation_id: Some(submission.run_id.to_string()),
            policy_version: None,
        })
        .await
        .map_err(OrmPublicError::from)?;
        counts.background_submissions_closed =
            counts.background_submissions_closed.saturating_add(1);
    }
    Ok(())
}

/// Post-apply validation inside the epoch transaction. Consents are checked
/// only right after closure; a consent granted after it is a fresh decision.
pub(super) async fn verify_closure(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    limits: AiRestoreCollectorLimits,
    include_consents: bool,
) -> Result<(), OrmPublicError> {
    for state in REUSABLE_APPROVAL_STATES {
        let remaining = tx
            .query::<AiApprovalRecord>()
            .filter(approval_state(state))
            .internal_limit(1)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if !remaining.is_empty() {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }
    for state in RESTORE_CLOSED_RUN_STATES {
        let remaining = tx
            .query::<AiRunRecord>()
            .filter(exact_state(state.as_str()))
            .internal_limit(bounded_limit(limits.maximum_runs()))
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if remaining.iter().any(|run| {
            run.lease_owner.is_some()
                || run.lease_expires_at.is_some()
                || run.lease_heartbeat_at.is_some()
                || run.attempt_id.is_some()
        }) {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }
    if include_consents {
        let consents = tx
            .query::<AiEgressConsentRecord>()
            .order_by(AiEgressConsentRecordOrderByInput {
                granted_at: Some(OrderDirection::Asc),
            })
            .internal_limit(bounded_limit(limits.maximum_egress_consents()))
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if consents.iter().any(|consent| consent.revoked_at.is_none()) {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }
    Ok(())
}

fn approval_state(state: &str) -> AiApprovalRecordWhereInput {
    AiApprovalRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}
