use sha2::{Digest, Sha256};

use super::{
    AiCollectedRestoreFacts, AiCollectedRestorePlan, AiExternalEffectState, AiRestoreAuditKind,
    AiRestoreAuditStatus, AiRestoreIssue, AiRestoreIssueSeverity, AiRestorePlan,
    AiRestoreSnapshotFacts, AiRestoredCoordinatorCheckpoint, AiRestoredRun, AiRestoredRunAction,
    AiRestoredRunDisposition,
};
use crate::AiRunState;

/// Pure reconciler. It plans database repairs but performs no I/O and no
/// external calls.
#[derive(Clone, Debug)]
pub struct AiRestoreReconciler {
    expected_module_fingerprint: String,
}

impl AiRestoreReconciler {
    /// Creates a reconciler for the compiled AI schema module.
    pub fn new(expected_module_fingerprint: impl Into<String>) -> Self {
        Self {
            expected_module_fingerprint: expected_module_fingerprint.into(),
        }
    }

    /// Builds an evidence-free preview from caller-supplied facts.
    ///
    /// Caller-supplied facts carry no audit evidence, so the preview always
    /// includes one fatal `AI_RESTORE_AUDIT_EVIDENCE_MISSING` issue per
    /// required audit and can never report readiness. Use
    /// [`Self::plan_collected`] with database-collected facts, and
    /// `OrmAiRuntimeRecoveryService::reconcile_restore` to apply
    /// closure. This method never resumes provider work or invokes
    /// application tools.
    pub fn plan(&self, facts: &AiRestoreSnapshotFacts) -> AiRestorePlan {
        let mut plan = self.plan_facts(facts);
        for audit in AiRestoreAuditKind::required() {
            plan.issues.push(AiRestoreIssue {
                code: "AI_RESTORE_AUDIT_EVIDENCE_MISSING".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: Some(audit.as_str().to_owned()),
            });
        }
        plan
    }

    fn plan_facts(&self, facts: &AiRestoreSnapshotFacts) -> AiRestorePlan {
        let mut issues = Vec::new();
        if facts.module_fingerprint != self.expected_module_fingerprint {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        for key_version in &facts.missing_key_versions {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_ENCRYPTION_KEY_MISSING".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: Some(key_version.clone()),
            });
        }
        if facts.invalid_attachment_metadata_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_ATTACHMENT_METADATA_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_attachment_object_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_ATTACHMENT_OBJECT_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_usage_fact_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_USAGE_FACT_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_budget_policy_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_BUDGET_POLICY_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_pricing_policy_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_PRICING_POLICY_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_skill_catalog_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_SKILL_CATALOG_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_rule_policy_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_RULE_POLICY_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_coordinator_checkpoint_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_context_checkpoint_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_CONTEXT_CHECKPOINT_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_provider_webhook_receipt_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_PROVIDER_WEBHOOK_RECEIPT_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_provider_background_submission_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_PROVIDER_BACKGROUND_SUBMISSION_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_provider_session_binding_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_PROVIDER_SESSION_BINDING_PRESENT".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_ui_intent_event_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_UI_INTENT_EVENT_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.invalid_session_retention_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_SESSION_RETENTION_INVALID".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.duplicate_stream_sequence_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_STREAM_SEQUENCE_DUPLICATE".to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: None,
            });
        }
        if facts.stream_gap_count > 0 {
            issues.push(AiRestoreIssue {
                code: "AI_RESTORE_STREAM_GAP_RESET_REQUIRED".to_owned(),
                severity: AiRestoreIssueSeverity::Warning,
                resource_ref: None,
            });
        }

        let run_actions = facts
            .runs
            .iter()
            .map(|run| AiRestoredRunAction {
                run_id: run.run_id,
                disposition: restored_run_disposition(run),
                clear_lease: true,
                reverify_provider_continuation: run.has_provider_continuation,
                reverify_provider_file: run.has_provider_file,
            })
            .collect();

        AiRestorePlan {
            expected_module_fingerprint: self.expected_module_fingerprint.clone(),
            run_actions,
            approvals_to_revalidate: facts.pending_approval_count,
            consents_to_revalidate: facts.pending_egress_consent_count,
            issues,
        }
    }

    /// Builds a fail-closed dry-run plan from database-collected facts.
    ///
    /// Every incomplete, truncated, or structurally invalid audit becomes a
    /// fatal issue. The returned digests bind the recovery epoch that
    /// `OrmAiRuntimeRecoveryService::reconcile_restore` records, but
    /// do not themselves prove application or validation.
    ///
    /// # Errors
    ///
    /// Returns [`crate::AiError::PersistenceFailed`] only if the redacted plan
    /// cannot be deterministically serialized for hashing.
    pub fn plan_collected(
        &self,
        collected: &AiCollectedRestoreFacts,
    ) -> Result<AiCollectedRestorePlan, crate::AiError> {
        let mut plan = self.plan_facts(collected.facts());
        for audit in AiRestoreAuditKind::required() {
            let status = collected
                .audit_statuses()
                .get(audit)
                .copied()
                .unwrap_or(AiRestoreAuditStatus::NotImplemented);
            let code = match status {
                AiRestoreAuditStatus::Complete => continue,
                AiRestoreAuditStatus::NotImplemented => "AI_RESTORE_AUDIT_INCOMPLETE",
                AiRestoreAuditStatus::LimitExceeded => "AI_RESTORE_COLLECTION_LIMIT_EXCEEDED",
                AiRestoreAuditStatus::Invalid { .. } => "AI_RESTORE_AUDIT_INVALID",
            };
            plan.issues.push(AiRestoreIssue {
                code: code.to_owned(),
                severity: AiRestoreIssueSeverity::Fatal,
                resource_ref: Some(audit.as_str().to_owned()),
            });
        }
        let facts_digest = collected.digest().to_owned();
        let encoded = serde_json::to_vec(&(&facts_digest, &plan))
            .map_err(|_| crate::AiError::PersistenceFailed)?;
        Ok(AiCollectedRestorePlan {
            plan,
            facts_digest,
            plan_digest: hex::encode(Sha256::digest(encoded)),
        })
    }
}

pub(crate) fn restored_run_disposition(run: &AiRestoredRun) -> AiRestoredRunDisposition {
    if run.state.is_terminal() {
        return AiRestoredRunDisposition::PreserveTerminal;
    }
    if run.state == AiRunState::RecoveryRequired {
        return AiRestoredRunDisposition::RecoveryRequired;
    }
    if matches!(
        run.state,
        AiRunState::WaitingApproval | AiRunState::WaitingTool | AiRunState::WaitingProvider
    ) {
        return AiRestoredRunDisposition::RecoveryRequired;
    }
    match run.external_effect {
        AiExternalEffectState::None | AiExternalEffectState::ProvenIdempotent => {
            AiRestoredRunDisposition::RequeueWithNewAttempt
        }
        AiExternalEffectState::Confirmed
            if run.state == AiRunState::Running
                && run.coordinator_checkpoint
                    == AiRestoredCoordinatorCheckpoint::SupervisedToolBatch
                && run.has_provider_continuation =>
        {
            AiRestoredRunDisposition::RequeueWithNewAttempt
        }
        AiExternalEffectState::Uncertain | AiExternalEffectState::Confirmed => {
            AiRestoredRunDisposition::RecoveryRequired
        }
    }
}
