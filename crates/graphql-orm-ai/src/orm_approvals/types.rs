use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use time::Duration;

use crate::{
    AiApprovalId, AiApprovalState, AiError, AiRunId, AiRunLease, AiScope, AiSessionId,
    ConsumedAiApproval,
};

/// Default cap on the lifetime of one approval: 24 hours from its creation.
///
/// A host changes it with [`AiApprovalServiceLimits::new`], up to
/// [`AI_APPROVAL_LIFETIME_CEILING`].
pub const AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME: Duration = Duration::hours(24);

/// Largest approval-lifetime cap a host may configure: seven days.
///
/// An approval is a one-shot authorization of one previewed action. The
/// preview and its resource versions go stale, so no configuration may keep
/// an approval decidable for longer than this.
pub const AI_APPROVAL_LIFETIME_CEILING: Duration = Duration::days(7);

/// Stored tool-call risk that forces step-up authentication on its approval.
pub(super) const HIGH_IMPACT_RISK: &str = "high_impact";
pub(super) const APPROVAL_BATCH_LOOKUP_SIZE: usize = 200;

/// Deployment-owned approval freshness, lifetime, and preview bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApprovalServiceLimits {
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_approval_lifetime: Duration,
}

impl AiApprovalServiceLimits {
    /// Creates validated approval-service limits.
    ///
    /// `maximum_approval_lifetime` caps the expiry a new approval may be
    /// given, measured from the moment it is requested. A request for a later
    /// expiry is refused. The default is
    /// [`AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME`]. The cap is applied when an
    /// approval is requested: an approval that is already pending keeps its
    /// recorded expiry, and
    /// [`AiApprovalWaitReconciliationLimits::maximum_pending_duration`]
    /// separately closes waits by age.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both durations are
    /// positive and the approval lifetime is at most
    /// [`AI_APPROVAL_LIFETIME_CEILING`].
    pub fn new(
        maximum_principal_age: Duration,
        maximum_approval_lifetime: Duration,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || !maximum_approval_lifetime.is_positive()
            || maximum_approval_lifetime > AI_APPROVAL_LIFETIME_CEILING
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-service limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_approval_lifetime,
        })
    }

    /// Configured cap on the lifetime of one approval.
    pub const fn maximum_approval_lifetime(&self) -> Duration {
        self.maximum_approval_lifetime
    }
}

impl Default for AiApprovalServiceLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::seconds(60),
            maximum_approval_lifetime: AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME,
        }
    }
}

/// Current deployment decision for one still-live approval wait.
///
/// This value proves only that the deployment's current wait policy was
/// evaluated. It is not approval authority and cannot authorize resolver or
/// provider execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiApprovalWaitPolicyDecision {
    continue_waiting: bool,
    policy_version: String,
}

impl AiApprovalWaitPolicyDecision {
    /// Allows the exact pending or approved wait to remain parked.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, overlong, or
    /// control-character-bearing policy version.
    pub fn continue_waiting(policy_version: impl Into<String>) -> Result<Self, AiError> {
        Self::new(true, policy_version.into())
    }

    /// Cancels the parked wait under current deployment policy.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, overlong, or
    /// control-character-bearing policy version.
    pub fn cancel(policy_version: impl Into<String>) -> Result<Self, AiError> {
        Self::new(false, policy_version.into())
    }

    /// Returns whether the wait may remain parked.
    pub const fn may_continue(&self) -> bool {
        self.continue_waiting
    }

    /// Returns the current deployment policy version.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    fn new(continue_waiting: bool, policy_version: String) -> Result<Self, AiError> {
        if policy_version.trim().is_empty()
            || policy_version.len() > 1_024
            || policy_version.chars().any(char::is_control)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-wait policy version".to_owned(),
            ));
        }
        Ok(Self {
            continue_waiting,
            policy_version,
        })
    }
}

/// Safe current context presented to approval-wait policy.
///
/// The context carries identifiers and durable state only. It contains no
/// approval preview, protected arguments, result content, or credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiApprovalWaitPolicyContext {
    pub(super) scope: AiScope,
    pub(super) session_id: AiSessionId,
    pub(super) run_id: AiRunId,
    pub(super) approval_id: AiApprovalId,
    pub(super) approval_state: AiApprovalState,
}

impl AiApprovalWaitPolicyContext {
    /// Returns the exact scope of the parked run.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Returns the owning session identifier.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Returns the parked run identifier.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Returns the exact approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Returns the durable approval state observed by the worker.
    pub const fn approval_state(&self) -> AiApprovalState {
        self.approval_state
    }
}

/// Deployment-owned current policy for live approval waits.
///
/// Implementations must evaluate current scope and principal authority. A
/// positive result only keeps a wait parked; it never resumes, consumes, or
/// executes the approved action.
#[async_trait]
pub trait AiApprovalWaitReconciliationPolicy: Send + Sync {
    /// Evaluates whether one exact pending or approved wait may remain parked.
    async fn evaluate_wait(
        &self,
        principal: &AuthPrincipal,
        context: &AiApprovalWaitPolicyContext,
    ) -> Result<AiApprovalWaitPolicyDecision, AiError>;
}

/// Deployment bounds for one approval-wait reconciliation pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApprovalWaitReconciliationLimits {
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_pending_duration: Duration,
    pub(super) maximum_candidate_scan: usize,
}

impl AiApprovalWaitReconciliationLimits {
    /// Creates validated reconciliation bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both durations are
    /// positive and the scan bound is in `1..=256`.
    pub fn new(
        maximum_principal_age: Duration,
        maximum_pending_duration: Duration,
        maximum_candidate_scan: usize,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || !maximum_pending_duration.is_positive()
            || !(1..=256).contains(&maximum_candidate_scan)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-wait reconciliation limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_pending_duration,
            maximum_candidate_scan,
        })
    }

    /// Returns the maximum accepted age of a rehydrated principal.
    pub const fn maximum_principal_age(&self) -> Duration {
        self.maximum_principal_age
    }

    /// Returns the hard deployment cutoff for a parked wait.
    pub const fn maximum_pending_duration(&self) -> Duration {
        self.maximum_pending_duration
    }

    /// Returns the maximum runs inspected by one pass.
    pub const fn maximum_candidate_scan(&self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiApprovalWaitReconciliationLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::seconds(60),
            maximum_pending_duration: Duration::hours(24),
            maximum_candidate_scan: 64,
        }
    }
}

/// Bounded outcome counts from one approval-wait reconciliation pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AiApprovalWaitReconciliationReport {
    /// Runs cancelled after explicit denial.
    pub cancelled_denied: usize,
    /// Runs cancelled after explicit revocation.
    pub cancelled_revoked: usize,
    /// Runs cancelled after approval or deployment expiry.
    pub cancelled_expired: usize,
    /// Runs cancelled by current deployment policy.
    pub cancelled_policy: usize,
    /// Runs cancelled because their stored principal reference is a legacy
    /// delegated or sessionless credential's, without resolving it.
    pub cancelled_delegated: usize,
    /// Malformed waits closed for operator recovery.
    pub recovery_required: usize,
    /// Current valid waits left parked.
    pub still_waiting: usize,
    /// Candidates concurrently changed before the transactional decision.
    pub raced: usize,
    /// Candidates skipped because their current authority, protection, state,
    /// or persistence operation could not be verified. They grant no authority.
    pub skipped: usize,
}

/// Result of parking a fenced run on one exact approval.
#[derive(Clone, Debug)]
pub struct AiRequestedApproval {
    pub(super) approval_id: AiApprovalId,
    pub(super) lease: AiRunLease,
}

impl AiRequestedApproval {
    /// Pending approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Waiting-approval fence proof.
    ///
    /// Stateless waits retain their renewed active lease. Retained-provider
    /// waits have atomically released the ordinary lease; this value carries
    /// only the exact source attempt and latest parked checkpoint for the
    /// confirmation handoff and cannot authorize another run mutation.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result and returns its waiting fence proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}

/// Result proving one-shot approval consumption and the renewed running fence.
#[derive(Clone, Debug)]
pub struct AiConsumedApproval {
    pub(super) approval: ConsumedAiApproval,
    pub(super) lease: AiRunLease,
}

impl AiConsumedApproval {
    /// Opaque exact consumption proof.
    pub fn approval(&self) -> &ConsumedAiApproval {
        &self.approval
    }

    /// Renewed running lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result into its proof and lease.
    pub fn into_parts(self) -> (ConsumedAiApproval, AiRunLease) {
        (self.approval, self.lease)
    }
}
