//! Public run-service limits, leases, completions, reports, and the service handle.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference};
use graphql_orm::db::Database;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::fencing::{MAXIMUM_PROVIDER_REFERENCE_BYTES, valid_safe_code};
use crate::{
    AiApprovalId, AiError, AiOrmBackend, AiRunCancellationHub, AiRunId, AiRunState, AiSessionId,
    AiToolCallId,
};

/// Deployment-owned hard limits for durable run workers.
///
/// These limits bound every candidate scan, lease, retry, and serialization
/// retry independently of GraphQL-managed configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRunServiceLimits {
    pub(super) lease_ttl: Duration,
    pub(super) maximum_retry_delay: Duration,
    pub(super) maximum_candidate_scan: usize,
    pub(super) maximum_run_retries: u32,
    pub(super) maximum_transaction_retries: usize,
    pub(super) lease_recovery_grace: Duration,
}

impl AiRunServiceLimits {
    /// Creates validated worker limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when a duration is not
    /// positive, a candidate scan is outside `1..=256`, more than 100 run
    /// retries are allowed, or more than 16 serialization retries are used.
    pub fn new(
        lease_ttl: Duration,
        maximum_retry_delay: Duration,
        maximum_candidate_scan: usize,
        maximum_run_retries: u32,
        maximum_transaction_retries: usize,
    ) -> Result<Self, AiError> {
        if !lease_ttl.is_positive()
            || !maximum_retry_delay.is_positive()
            || !(1..=256).contains(&maximum_candidate_scan)
            || maximum_run_retries > 100
            || maximum_transaction_retries > 16
        {
            return Err(AiError::InvalidConfiguration(
                "invalid deployment run-service limits".to_owned(),
            ));
        }
        Ok(Self {
            lease_ttl,
            maximum_retry_delay,
            maximum_candidate_scan,
            maximum_run_retries,
            maximum_transaction_retries,
            lease_recovery_grace: default_lease_recovery_grace(lease_ttl),
        })
    }

    /// Returns these limits with a clock-skew grace for expired-lease
    /// recovery.
    ///
    /// Lease expiry is stamped by the worker that claimed or renewed the
    /// lease, while [`OrmAiRunService::recover_expired_leases`] compares it
    /// with the recovering process's clock. A recovering process whose clock
    /// runs ahead could otherwise close a live lease. Recovery treats a lease
    /// as expired only once it is older than this grace. Ownership never
    /// depends on it: every write remains fenced by attempt, generation and
    /// row version.
    ///
    /// The default, set by [`Self::new`], is a quarter of the lease TTL in
    /// whole seconds, at most 30 seconds. Pass [`Duration::ZERO`] to recover
    /// a lease as soon as it expires by the recovering process's clock.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the grace is negative or
    /// longer than the lease TTL.
    pub fn with_lease_recovery_grace(mut self, grace: Duration) -> Result<Self, AiError> {
        if grace.is_negative() || grace > self.lease_ttl {
            return Err(AiError::InvalidConfiguration(
                "invalid lease recovery grace".to_owned(),
            ));
        }
        self.lease_recovery_grace = grace;
        Ok(self)
    }

    /// Returns the clock-skew grace applied before an expired lease is
    /// recovered.
    pub const fn lease_recovery_grace(&self) -> Duration {
        self.lease_recovery_grace
    }

    /// Returns the duration of every newly issued or renewed lease.
    pub const fn lease_ttl(&self) -> Duration {
        self.lease_ttl
    }

    /// Returns the maximum number of rows considered by one claim/recovery pass.
    pub const fn maximum_candidate_scan(&self) -> usize {
        self.maximum_candidate_scan
    }
}

/// Upper bound of the default expired-lease recovery grace.
const MAXIMUM_DEFAULT_LEASE_RECOVERY_GRACE_SECONDS: i64 = 30;

/// A quarter of the lease TTL in whole seconds, at most 30 seconds.
fn default_lease_recovery_grace(lease_ttl: Duration) -> Duration {
    Duration::seconds(
        (lease_ttl.whole_seconds() / 4).clamp(0, MAXIMUM_DEFAULT_LEASE_RECOVERY_GRACE_SECONDS),
    )
}

/// Exact in-memory proof of one current durable run claim.
///
/// Fields are private so callers cannot manufacture a lease. The value alone
/// does not authorize a write: every service operation re-reads the run and
/// verifies its run ID, attempt ID, generation, owner, expiry, state, linked
/// checkpoint, and row version in a state-machine transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRunLease {
    pub(super) run_id: AiRunId,
    pub(super) session_id: AiSessionId,
    pub(super) input_message_id: Uuid,
    pub(super) principal_reference: PrincipalReference,
    pub(super) attempt_id: Uuid,
    pub(super) worker_id: String,
    pub(super) lease_generation: i64,
    pub(super) lease_expires_at: OffsetDateTime,
    pub(super) row_version: i64,
    pub(super) state: AiRunState,
    pub(super) retry_count: u32,
    pub(super) latest_checkpoint_id: Option<Uuid>,
    pub(super) recovery_epoch_id: Option<Uuid>,
}

impl AiRunLease {
    /// Run identifier.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Session identifier.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// User message that initiated the run.
    pub const fn input_message_id(&self) -> Uuid {
        self.input_message_id
    }

    /// Safe durable principal reference requiring fresh rehydration before
    /// provider egress, tools, approvals, and long-running checkpoints.
    pub fn principal_reference(&self) -> &PrincipalReference {
        &self.principal_reference
    }

    /// Current attempt identifier.
    pub const fn attempt_id(&self) -> Uuid {
        self.attempt_id
    }

    /// Worker owner of the claim.
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    /// Monotonic durable fencing generation.
    pub const fn lease_generation(&self) -> i64 {
        self.lease_generation
    }

    /// Current lease expiry.
    pub const fn lease_expires_at(&self) -> OffsetDateTime {
        self.lease_expires_at
    }

    /// Current run state observed by the service.
    pub const fn state(&self) -> AiRunState {
        self.state
    }

    /// Number of previously scheduled retries.
    pub const fn retry_count(&self) -> u32 {
        self.retry_count
    }

    /// Latest fenced coordinator checkpoint linked to this lease, if any.
    ///
    /// A checkpoint ID alone is not resume authority. It must be validated and
    /// adopted by the protected checkpoint service under the current fence.
    pub const fn latest_checkpoint_id(&self) -> Option<Uuid> {
        self.latest_checkpoint_id
    }

    /// Recovery epoch the lease was granted under.
    ///
    /// Every fenced write re-checks inside its transaction that this equals
    /// the store's current live epoch, and gate-guarded services require it
    /// to equal [`crate::AiRuntimeStartGate::epoch_id`].
    pub const fn recovery_epoch_id(&self) -> Option<Uuid> {
        self.recovery_epoch_id
    }

    #[cfg(test)]
    pub(crate) fn test_running(principal_reference: PrincipalReference) -> Self {
        Self {
            run_id: AiRunId::new(),
            session_id: AiSessionId::new(),
            input_message_id: Uuid::new_v4(),
            principal_reference,
            attempt_id: Uuid::new_v4(),
            worker_id: "coordinator-test-worker".to_owned(),
            lease_generation: 1,
            lease_expires_at: OffsetDateTime::now_utc() + Duration::minutes(5),
            row_version: 1,
            state: AiRunState::Running,
            retry_count: 0,
            latest_checkpoint_id: None,
            recovery_epoch_id: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_with_checkpoint(&self, checkpoint_id: Uuid) -> Self {
        let mut lease = self.clone();
        lease.latest_checkpoint_id = Some(checkpoint_id);
        lease
    }

    #[cfg(test)]
    pub(crate) fn test_without_checkpoint(&self) -> Self {
        let mut lease = self.clone();
        lease.latest_checkpoint_id = None;
        lease
    }

    #[cfg(test)]
    pub(crate) fn test_with_state(&self, state: AiRunState) -> Self {
        let mut lease = self.clone();
        lease.state = state;
        lease
    }
}

/// Server-authored immutable outcome for a claimed run attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRunCompletion {
    pub(super) final_state: AiRunState,
    pub(super) outcome_code: String,
    pub(super) error_code: Option<String>,
    pub(super) provider_response_id: Option<String>,
}

impl AiRunCompletion {
    /// Creates a terminal or recovery-required attempt outcome.
    ///
    /// Outcome and error values must be stable, redacted machine codes. They
    /// must never contain provider diagnostics, prompts, tool arguments, or
    /// response content.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a non-final state, malformed safe
    /// code, oversized provider reference, or inconsistent success/error pair.
    pub fn new(
        final_state: AiRunState,
        outcome_code: impl Into<String>,
        error_code: Option<String>,
        provider_response_id: Option<String>,
    ) -> Result<Self, AiError> {
        let outcome_code = outcome_code.into();
        if !matches!(
            final_state,
            AiRunState::Completed
                | AiRunState::Failed
                | AiRunState::Cancelled
                | AiRunState::RecoveryRequired
        ) || !valid_safe_code(&outcome_code)
            || error_code
                .as_deref()
                .is_some_and(|code| !valid_safe_code(code))
            || provider_response_id.as_ref().is_some_and(|value| {
                value.is_empty() || value.len() > MAXIMUM_PROVIDER_REFERENCE_BYTES
            })
            || (final_state == AiRunState::Completed && error_code.is_some())
        {
            return Err(AiError::InvalidInput(
                "invalid redacted run completion".to_owned(),
            ));
        }
        Ok(Self {
            final_state,
            outcome_code,
            error_code,
            provider_response_id,
        })
    }

    /// Durable run state produced by the outcome.
    pub const fn final_state(&self) -> AiRunState {
        self.final_state
    }

    /// Stable redacted outcome code recorded on the immutable attempt outcome.
    ///
    /// This is server-owned classification, never provider diagnostics, a
    /// prompt, a tool argument, or response content.
    pub fn outcome_code(&self) -> &str {
        &self.outcome_code
    }

    #[cfg(test)]
    pub(crate) fn test_error_code(&self) -> Option<&str> {
        self.error_code.as_deref()
    }
}

/// Bounded result of expired-lease reconciliation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiRunRecoveryReport {
    /// Claims that expired before provider execution and were safely requeued,
    /// and approved runs whose claimed approval was not used and can be claimed
    /// again.
    pub requeued: u32,
    /// Expired running attempts whose exact completed read-only tool batch was
    /// retained for current-principal validation and one fenced adoption.
    pub checkpoint_requeued: u32,
    /// Claims moved to manual/privileged recovery because external execution
    /// may have happened.
    pub recovery_required: u32,
    /// Pre-provider claims and unused approval claims failed because their retry
    /// ceiling was exhausted.
    pub failed: u32,
    /// Expired attempts finalized successfully because an exact same-transaction
    /// assistant-output checkpoint proved final protected output persistence.
    pub completed: u32,
    /// Expired rows whose durable lease or checkpoint state was malformed.
    /// Each was closed as `RecoveryRequired` with
    /// `lease_recovery_state_invalid` and audited; the pass continued.
    pub quarantined: u32,
    /// Rows or reservations whose reconciliation transaction failed in this
    /// pass. The next pass tries them again. They are unchanged, except that a
    /// run with a linked row that could not be read counts the pass as a retry,
    /// at most once in 15 minutes.
    pub skipped: u32,
    /// Expired `reserved` or `uncertain` budget reservations whose attempt no
    /// longer holds a live lease, settled by committing the full reserved
    /// estimate as spend.
    pub budget_reservations_settled: u32,
}

/// Fenced worker handoff for one human-approved waiting run.
///
/// The handoff preserves the original attempt and generation because the
/// approval, provider usage, and staged tool call are bound to them. It still
/// fences the former worker by atomically replacing the lease owner, expiry,
/// heartbeat, and row-version proof. This value is not approval consumption
/// and grants no resolver, rule, egress, or tool authority.
#[derive(Clone, Debug)]
pub struct AiApprovedRunClaim {
    pub(super) approval_id: AiApprovalId,
    pub(super) tool_call_id: AiToolCallId,
    pub(super) lease: AiRunLease,
}

impl AiApprovedRunClaim {
    /// Exact approved, unconsumed one-shot request selected by the handoff.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Exact staged consequential tool selected by the handoff.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// New owner/row-version fence in `WaitingTool` while approval is
    /// revalidated for consumption.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the claim into its exact IDs and waiting lease.
    pub fn into_parts(self) -> (AiApprovalId, AiToolCallId, AiRunLease) {
        (self.approval_id, self.tool_call_id, self.lease)
    }

    #[cfg(test)]
    pub(crate) fn test_claim(lease: AiRunLease) -> Self {
        Self {
            approval_id: AiApprovalId::new(),
            tool_call_id: AiToolCallId::new(),
            lease,
        }
    }
}

/// Durable worker queue implemented only through generated `graphql-orm`
/// repositories and state-machine transactions.
#[derive(Clone)]
pub struct OrmAiRunService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    pub(super) host_database: Database<AiOrmBackend>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiRunServiceLimits,
    pub(super) cancellation_hub: Option<Arc<AiRunCancellationHub>>,
    pub(super) approved_sweep: Arc<std::sync::Mutex<super::approval_handoff::ApprovedSweep>>,
}
