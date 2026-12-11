use std::time::Duration;

use super::super::{AiRestorePlanTelemetry, AiRestoreReadinessTelemetry, AiTelemetryOperationId};
use crate::{AiRestorePlan, AiRestoredRunDisposition, AiRuntimeReadinessReport};

impl AiRestorePlanTelemetry {
    /// Projects a restore plan without fingerprints, issue text, or run IDs.
    pub fn from_plan(
        operation_id: AiTelemetryOperationId,
        duration: Duration,
        plan: &AiRestorePlan,
    ) -> Self {
        let mut preserved_terminal = 0_u64;
        let mut requeued = 0_u64;
        let mut recovery_required = 0_u64;
        for action in &plan.run_actions {
            match action.disposition {
                AiRestoredRunDisposition::PreserveTerminal => preserved_terminal += 1,
                AiRestoredRunDisposition::RequeueWithNewAttempt => requeued += 1,
                AiRestoredRunDisposition::RecoveryRequired => recovery_required += 1,
            }
        }
        let fatal_issues = plan.fatal_issue_count();
        Self {
            operation_id,
            duration,
            preserved_terminal,
            requeued,
            recovery_required,
            approvals_to_revalidate: plan.approvals_to_revalidate,
            consents_to_revalidate: plan.consents_to_revalidate,
            fatal_issues,
            warning_issues: u64::try_from(plan.issues.len())
                .unwrap_or(u64::MAX)
                .saturating_sub(fatal_issues),
        }
    }

    /// Telemetry-only operation correlation.
    pub const fn operation_id(self) -> AiTelemetryOperationId {
        self.operation_id
    }

    /// Completed planning duration.
    pub const fn duration(self) -> Duration {
        self.duration
    }

    /// Terminal runs preserved.
    pub const fn preserved_terminal(self) -> u64 {
        self.preserved_terminal
    }

    /// Runs safe to requeue under a new fence.
    pub const fn requeued(self) -> u64 {
        self.requeued
    }

    /// Runs requiring manual recovery.
    pub const fn recovery_required(self) -> u64 {
        self.recovery_required
    }

    /// Approval rows requiring current-policy revalidation.
    pub const fn approvals_to_revalidate(self) -> u64 {
        self.approvals_to_revalidate
    }

    /// Egress-consent rows requiring current-policy revalidation.
    pub const fn consents_to_revalidate(self) -> u64 {
        self.consents_to_revalidate
    }

    /// Fatal restore issues.
    pub const fn fatal_issues(self) -> u64 {
        self.fatal_issues
    }

    /// Nonfatal restore warnings.
    pub const fn warning_issues(self) -> u64 {
        self.warning_issues
    }
}

impl AiRestoreReadinessTelemetry {
    /// Projects readiness without copying the module fingerprint.
    pub fn from_report(
        operation_id: AiTelemetryOperationId,
        report: &AiRuntimeReadinessReport,
    ) -> Self {
        Self {
            operation_id,
            executor_bound: report.executor_bound,
            restore_reconciled: report.restore_reconciled,
            fatal_issue_count: report.fatal_issue_count,
            non_fingerprint_requirements_ready: report.executor_bound
                && report.restore_reconciled
                && report.fatal_issue_count == 0,
        }
    }

    /// Telemetry-only operation correlation.
    pub const fn operation_id(self) -> AiTelemetryOperationId {
        self.operation_id
    }

    /// Whether the finished host GraphQL executor was bound.
    pub const fn executor_bound(self) -> bool {
        self.executor_bound
    }

    /// Whether restore reconciliation completed.
    pub const fn restore_reconciled(self) -> bool {
        self.restore_reconciled
    }

    /// Fatal issue count.
    pub const fn fatal_issue_count(self) -> u64 {
        self.fatal_issue_count
    }

    /// Content-free readiness evaluation, excluding the fingerprint comparison.
    ///
    /// The authoritative start gate separately compares the exact private
    /// module fingerprint; this convenience value is not startup authority.
    pub const fn non_fingerprint_requirements_ready(self) -> bool {
        self.non_fingerprint_requirements_ready
    }
}
