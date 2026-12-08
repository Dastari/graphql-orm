//! Collected restore snapshot assembly and conservative run classification.

use std::collections::{BTreeMap, BTreeSet};

use super::limits::{
    AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits, AiRestorePolicyAuditLimits,
};
use super::support::{audit_status, serialized_digest};
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::persistence::{
    AiApprovalRecord, AiAttachmentArtifactRecord, AiAttachmentRecord, AiAuditEventRecord,
    AiBudgetPolicyRecord, AiEgressConsentRecord, AiMessageRecord, AiPricingPolicyRecord,
    AiRunRecord, AiSessionRecord, AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaiterRecord,
};
use crate::{
    AiCollectedRestoreFacts, AiError, AiExternalEffectState, AiRestoreAuditKind,
    AiRestoreAuditStatus, AiRestoreSnapshotFacts, AiRestoredCoordinatorCheckpoint, AiRestoredRun,
    AiRunId, AiRunState,
};

pub(super) struct CollectedRows {
    pub(super) runs: Vec<AiRunRecord>,
    pub(super) approvals: Vec<AiApprovalRecord>,
    pub(super) egress_consents: Vec<AiEgressConsentRecord>,
    pub(super) provider_sessions: Vec<AiProviderSessionBindingRecord>,
    pub(super) subscription_waiters: Vec<AiSubscriptionWaiterRecord>,
    pub(super) subscription_wait_adoptions: Vec<AiSubscriptionWaitAdoptionRecord>,
    pub(super) policies: Option<CollectedPolicyRows>,
    pub(super) attachments: Option<CollectedAttachmentMetadataRows>,
}

pub(super) struct CollectedPolicyRows {
    pub(super) limits: AiRestorePolicyAuditLimits,
    pub(super) budget_policies: Vec<AiBudgetPolicyRecord>,
    pub(super) pricing_policies: Vec<AiPricingPolicyRecord>,
    pub(super) pricing_audits: Vec<AiAuditEventRecord>,
    pub(super) budget_provision_audits: Vec<AiAuditEventRecord>,
}

pub(super) struct CollectedAttachmentMetadataRows {
    pub(super) limits: AiRestoreAttachmentMetadataAuditLimits,
    pub(super) attachments: Vec<AiAttachmentRecord>,
    pub(super) artifacts: Vec<AiAttachmentArtifactRecord>,
    pub(super) sessions: BTreeMap<graphql_orm::uuid::Uuid, Option<AiSessionRecord>>,
    pub(super) messages: BTreeMap<graphql_orm::uuid::Uuid, Option<AiMessageRecord>>,
}

impl CollectedRows {
    pub(super) fn into_facts(
        mut self,
        module_fingerprint: String,
        limits: AiRestoreCollectorLimits,
    ) -> Result<AiCollectedRestoreFacts, AiError> {
        let mut statuses = AiRestoreAuditKind::required()
            .iter()
            .copied()
            .map(|audit| (audit, AiRestoreAuditStatus::NotImplemented))
            .collect::<BTreeMap<_, _>>();

        // The query may cut through equal timestamp values, but an overflowed
        // category is discarded in full. Only complete result sets reach the
        // canonical in-memory `(timestamp, id)` ordering and evidence digest.
        let runs_truncated = self.runs.len() > limits.maximum_runs();
        if runs_truncated {
            self.runs.clear();
        }
        self.runs.sort_by_key(|run| (run.created_at, run.id));
        let run_evidence = self
            .runs
            .iter()
            .map(|run| (run.id, run.row_version, run.state.clone()))
            .collect::<Vec<_>>();
        let mut invalid_runs = 0_u64;
        let mut runs = Vec::with_capacity(self.runs.len());
        for run in self.runs {
            match super::classify_restored_run(&run) {
                Some(restored) => runs.push(restored),
                None => invalid_runs += 1,
            }
        }
        statuses.insert(
            AiRestoreAuditKind::RunRecoveryClassification,
            audit_status(runs_truncated, invalid_runs),
        );

        let approvals_truncated = self.approvals.len() > limits.maximum_approvals();
        if approvals_truncated {
            self.approvals.clear();
        }
        self.approvals
            .sort_by_key(|approval| (approval.created_at, approval.id));
        let approval_evidence = self
            .approvals
            .iter()
            .map(|approval| (approval.id, approval.row_version, approval.state.clone()))
            .collect::<Vec<_>>();
        let mut invalid_approvals = 0_u64;
        let mut pending_approval_count = 0_u64;
        for approval in self.approvals {
            if !matches!(
                approval.state.as_str(),
                "pending"
                    | "approved"
                    | "resume_claimed"
                    | "denied"
                    | "expired"
                    | "revoked"
                    | "consumed"
            ) || approval.maximum_uses < 1
                || approval.consumed_uses < 0
                || approval.consumed_uses > approval.maximum_uses
            {
                invalid_approvals += 1;
                continue;
            }
            if matches!(
                approval.state.as_str(),
                "pending" | "approved" | "resume_claimed"
            ) && approval.consumed_uses < approval.maximum_uses
            {
                pending_approval_count += 1;
            }
        }
        statuses.insert(
            AiRestoreAuditKind::ApprovalRevalidationCandidates,
            audit_status(approvals_truncated, invalid_approvals),
        );

        let consents_truncated = self.egress_consents.len() > limits.maximum_egress_consents();
        if consents_truncated {
            self.egress_consents.clear();
        }
        self.egress_consents
            .sort_by_key(|consent| (consent.granted_at, consent.id));
        let consent_evidence = self
            .egress_consents
            .iter()
            .map(|consent| (consent.id, consent.row_version, consent.revoked_at))
            .collect::<Vec<_>>();
        let mut invalid_consents = 0_u64;
        let mut pending_egress_consent_count = 0_u64;
        for consent in self.egress_consents {
            if consent.principal_subject.is_empty()
                || consent.scope_kind.is_empty()
                || consent.scope_id.is_empty()
                || consent.destination.is_empty()
                || consent.capability.is_empty()
                || consent.purpose.is_empty()
                || consent.purpose_grant_reference.is_empty()
                || consent.manifest_constraints_hash.is_empty()
                || consent.assurance.is_empty()
                || consent.expires_at < consent.granted_at
                || consent
                    .revoked_at
                    .is_some_and(|revoked_at| revoked_at < consent.granted_at)
            {
                invalid_consents += 1;
                continue;
            }
            if consent.revoked_at.is_none() {
                pending_egress_consent_count += 1;
            }
        }
        statuses.insert(
            AiRestoreAuditKind::EgressConsentRevalidationCandidates,
            audit_status(consents_truncated, invalid_consents),
        );

        let invalid_provider_session_binding_count =
            u64::try_from(self.provider_sessions.len()).map_err(|_| AiError::PersistenceFailed)?;
        let provider_session_evidence = self
            .provider_sessions
            .iter()
            .map(|binding| (binding.id, binding.row_version, binding.state.clone()))
            .collect::<Vec<_>>();
        statuses.insert(
            AiRestoreAuditKind::ProviderSessionBindings,
            if invalid_provider_session_binding_count == 0 {
                AiRestoreAuditStatus::Complete
            } else {
                AiRestoreAuditStatus::Invalid {
                    count: invalid_provider_session_binding_count,
                }
            },
        );
        let waits_truncated = self.subscription_waiters.len() > limits.maximum_runs();
        let adoptions_truncated = self.subscription_wait_adoptions.len() > limits.maximum_runs();
        let adoption_states = self
            .subscription_wait_adoptions
            .iter()
            .map(|adoption| (adoption.waiter_id, adoption.state.as_str()))
            .collect::<BTreeMap<_, _>>();
        let waiter_ids = self
            .subscription_waiters
            .iter()
            .map(|waiter| waiter.id)
            .collect::<BTreeSet<_>>();
        let invalid_waiters = self
            .subscription_waiters
            .iter()
            .filter(|waiter| match waiter.state.as_str() {
                "waiting" | "claimed" => true,
                "adopted" => adoption_states
                    .get(&waiter.id)
                    .is_none_or(|state| *state != "consumed"),
                "cancelled" | "failed" | "recovery_required" => false,
                _ => true,
            })
            .count();
        let invalid_adoptions = self
            .subscription_wait_adoptions
            .iter()
            .filter(|adoption| {
                !waiter_ids.contains(&adoption.waiter_id)
                    || !matches!(
                        adoption.state.as_str(),
                        "queued" | "claimed" | "consumed" | "cancelled" | "recovery_required"
                    )
            })
            .count();
        let invalid_subscription_wait_count =
            u64::try_from(invalid_waiters.saturating_add(invalid_adoptions))
                .map_err(|_| AiError::PersistenceFailed)?
                .saturating_add(u64::from(waits_truncated || adoptions_truncated));
        let subscription_wait_evidence = self
            .subscription_waiters
            .iter()
            .map(|waiter| (waiter.id, waiter.row_version, waiter.state.clone()))
            .collect::<Vec<_>>();
        let subscription_adoption_evidence = self
            .subscription_wait_adoptions
            .iter()
            .map(|adoption| (adoption.id, adoption.row_version, adoption.state.clone()))
            .collect::<Vec<_>>();
        if invalid_subscription_wait_count > 0 {
            statuses.insert(
                AiRestoreAuditKind::CoordinatorCheckpoints,
                AiRestoreAuditStatus::Invalid {
                    count: invalid_subscription_wait_count,
                },
            );
        }

        let mut invalid_budget_policy_count = 0_u64;
        let mut invalid_pricing_policy_count = 0_u64;
        let policy_evidence = if let Some(policies) = self.policies {
            let outcome = policies.audit()?;
            invalid_budget_policy_count = outcome.invalid_budget_policy_count;
            invalid_pricing_policy_count = outcome.invalid_pricing_policy_count;
            statuses.insert(AiRestoreAuditKind::BudgetPolicies, outcome.budget_status);
            statuses.insert(AiRestoreAuditKind::PricingPolicies, outcome.pricing_status);
            Some(outcome.evidence)
        } else {
            None
        };

        let mut invalid_attachment_metadata_count = 0_u64;
        let attachment_metadata_evidence = if let Some(attachments) = self.attachments {
            let outcome = attachments.audit()?;
            invalid_attachment_metadata_count = outcome.invalid_count;
            statuses.insert(AiRestoreAuditKind::AttachmentMetadataGraph, outcome.status);
            Some(outcome.evidence)
        } else {
            None
        };

        let source_rows_digest = serialized_digest(&(
            run_evidence,
            approval_evidence,
            consent_evidence,
            provider_session_evidence,
            subscription_wait_evidence,
            subscription_adoption_evidence,
            policy_evidence,
            attachment_metadata_evidence,
        ))?;
        AiCollectedRestoreFacts::new(
            AiRestoreSnapshotFacts {
                module_fingerprint,
                missing_key_versions: Vec::new(),
                runs,
                pending_approval_count,
                pending_egress_consent_count,
                invalid_attachment_metadata_count,
                invalid_attachment_object_count: 0,
                invalid_usage_fact_count: 0,
                invalid_budget_policy_count,
                invalid_pricing_policy_count,
                invalid_skill_catalog_count: 0,
                invalid_rule_policy_count: 0,
                invalid_coordinator_checkpoint_count: invalid_subscription_wait_count,
                invalid_context_checkpoint_count: 0,
                invalid_provider_webhook_receipt_count: 0,
                invalid_provider_background_submission_count: 0,
                invalid_provider_session_binding_count,
                invalid_ui_intent_event_count: 0,
                invalid_session_retention_count: 0,
                duplicate_stream_sequence_count: 0,
                stream_gap_count: 0,
            },
            statuses,
            source_rows_digest,
        )
    }
}

/// Conservatively classifies one restored run row.
///
/// Returns `None` for a row that fails structural validation. Only a pristine
/// queued row or a first unstarted lease is classified as effect-free; every
/// other non-terminal state is uncertain.
pub(crate) fn classify_restored_run(run: &AiRunRecord) -> Option<AiRestoredRun> {
    let state = AiRunState::from_persisted(&run.state)?;
    if run.retry_count < 0 || run.lease_generation < 0 {
        return None;
    }
    let external_effect = match state {
        AiRunState::Queued
            if run.attempt_id.is_none()
                && run.lease_owner.is_none()
                && run.lease_generation == 0
                && run.lease_expires_at.is_none()
                && run.lease_heartbeat_at.is_none()
                && run.retry_count == 0
                && run.latest_checkpoint_id.is_none() =>
        {
            AiExternalEffectState::None
        }
        AiRunState::Leased
            if run.attempt_id.is_some()
                && run.lease_owner.is_some()
                && run.lease_generation == 1
                && run.lease_expires_at.is_some()
                && run.lease_heartbeat_at.is_some()
                && run.retry_count == 0
                && run.latest_checkpoint_id.is_none() =>
        {
            AiExternalEffectState::None
        }
        AiRunState::Completed | AiRunState::Failed | AiRunState::Cancelled => {
            AiExternalEffectState::Confirmed
        }
        AiRunState::Queued
        | AiRunState::Leased
        | AiRunState::RetryScheduled
        | AiRunState::Running
        | AiRunState::WaitingApproval
        | AiRunState::WaitingTool
        | AiRunState::WaitingReauth
        | AiRunState::WaitingProvider
        | AiRunState::WaitingSubscription
        | AiRunState::RecoveryRequired => AiExternalEffectState::Uncertain,
    };
    Some(AiRestoredRun {
        run_id: AiRunId(run.id),
        state,
        external_effect,
        coordinator_checkpoint: AiRestoredCoordinatorCheckpoint::None,
        has_provider_continuation: false,
        has_provider_file: false,
    })
}
