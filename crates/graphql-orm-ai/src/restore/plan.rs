use serde::{Deserialize, Serialize};

use crate::AiRunId;

/// Planned recovery disposition for one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRestoredRunDisposition {
    /// Preserve a terminal state.
    PreserveTerminal,
    /// Requeue using a new attempt and fencing generation.
    RequeueWithNewAttempt,
    /// Require manual recovery review and never replay automatically.
    RecoveryRequired,
}

/// Redacted planned run repair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRestoredRunAction {
    /// Run ID.
    pub run_id: AiRunId,
    /// Recovery disposition.
    pub disposition: AiRestoredRunDisposition,
    /// Lease owner/attempt/expiry/heartbeat must be cleared.
    pub clear_lease: bool,
    /// Provider continuation must be reverified before use.
    pub reverify_provider_continuation: bool,
    /// Provider file must be reverified before use.
    pub reverify_provider_file: bool,
}

/// Stable restore issue severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRestoreIssueSeverity {
    /// Prevents runtime startup.
    Fatal,
    /// Requires reset/review but can be represented safely.
    Warning,
}

/// Redacted restore issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRestoreIssue {
    /// Stable issue code.
    pub code: String,
    /// Severity.
    pub severity: AiRestoreIssueSeverity,
    /// Affected safe reference when useful.
    pub resource_ref: Option<String>,
}

/// Dry-run restore reconciliation plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRestorePlan {
    /// Expected compiled module fingerprint.
    pub expected_module_fingerprint: String,
    /// Run repairs.
    pub run_actions: Vec<AiRestoredRunAction>,
    /// Pending approvals to expire/revalidate.
    pub approvals_to_revalidate: u64,
    /// Pending egress consents to expire/revalidate.
    pub consents_to_revalidate: u64,
    /// Redacted issues.
    pub issues: Vec<AiRestoreIssue>,
}

impl AiRestorePlan {
    /// Returns fatal issue count.
    pub fn fatal_issue_count(&self) -> u64 {
        self.issues
            .iter()
            .filter(|issue| issue.severity == AiRestoreIssueSeverity::Fatal)
            .count() as u64
    }
}

/// Restore plan bound to one exact database-collected fact set.
///
/// This remains a dry-run artifact. Neither this value nor its digests prove
/// that any mutation or post-apply validation occurred.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCollectedRestorePlan {
    pub(super) plan: AiRestorePlan,
    pub(super) facts_digest: String,
    pub(super) plan_digest: String,
}

impl AiCollectedRestorePlan {
    /// Returns the redacted dry-run plan.
    pub fn plan(&self) -> &AiRestorePlan {
        &self.plan
    }

    /// Digest of the exact collected facts used to build this plan.
    pub fn facts_digest(&self) -> &str {
        &self.facts_digest
    }

    /// Stable SHA-256 digest binding the facts digest and dry-run plan.
    pub fn plan_digest(&self) -> &str {
        &self.plan_digest
    }
}
