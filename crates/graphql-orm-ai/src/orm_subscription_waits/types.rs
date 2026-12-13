//! Public limits, registration context and worker results of durable waits.

use time::{Duration, OffsetDateTime};

use crate::{
    AiAgentRuleResolution, AiError, AiRuleRunUsage, AiScope, AiSubscriptionWaiterId, AiToolCallId,
    AiToolResultEgressRoute,
};

/// Deployment-owned persistence and worker ceilings for durable waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSubscriptionWaitLimits {
    pub(super) claim_ttl: Duration,
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_candidate_scan: usize,
    pub(super) maximum_transaction_retries: usize,
    pub(super) maximum_protected_request_bytes: usize,
    pub(super) maximum_event_bytes: usize,
}

impl AiSubscriptionWaitLimits {
    /// Creates validated waiter limits.
    ///
    /// # Errors
    ///
    /// Returns an error unless durations are positive and at most one hour,
    /// candidate scans are `1..=256`, transaction retries are at most 16 and
    /// protected request/event ceilings are `1..=64 MiB`.
    pub fn new(
        claim_ttl: Duration,
        maximum_principal_age: Duration,
        maximum_candidate_scan: usize,
        maximum_transaction_retries: usize,
        maximum_protected_request_bytes: usize,
        maximum_event_bytes: usize,
    ) -> Result<Self, AiError> {
        const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
        if !claim_ttl.is_positive()
            || claim_ttl > Duration::hours(1)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
            || !(1..=256).contains(&maximum_candidate_scan)
            || maximum_transaction_retries > 16
            || !(1..=MAXIMUM_BYTES).contains(&maximum_protected_request_bytes)
            || !(1..=MAXIMUM_BYTES).contains(&maximum_event_bytes)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid durable subscription-wait limits".to_owned(),
            ));
        }
        Ok(Self {
            claim_ttl,
            maximum_principal_age,
            maximum_candidate_scan,
            maximum_transaction_retries,
            maximum_protected_request_bytes,
            maximum_event_bytes,
        })
    }

    /// Waiter-worker lease duration. This is never a run/provider lease.
    pub const fn claim_ttl(self) -> Duration {
        self.claim_ttl
    }

    /// Maximum waiter rows considered by one claim pass.
    pub const fn maximum_candidate_scan(self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiSubscriptionWaitLimits {
    fn default() -> Self {
        Self {
            claim_ttl: Duration::minutes(2),
            maximum_principal_age: Duration::minutes(5),
            maximum_candidate_scan: 50,
            maximum_transaction_retries: 4,
            maximum_protected_request_bytes: 512 * 1024,
            maximum_event_bytes: 512 * 1024,
        }
    }
}

/// Server-owned provider/checkpoint context needed to resume one wait result.
#[derive(Clone, Debug)]
pub struct AiSubscriptionWaitRegistrationContext {
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: AiToolResultEgressRoute,
    pub(super) rules: AiAgentRuleResolution,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) delivery: Option<crate::AiCapabilityDeliveryTurn>,
}

impl AiSubscriptionWaitRegistrationContext {
    /// Creates the exact continuation context observed after a provider turn.
    ///
    /// # Errors
    ///
    /// Returns an error for empty/oversized correlation, mismatched scope or
    /// zero provider/tool counts.
    pub fn new(
        scope: AiScope,
        correlation_id: impl Into<String>,
        result_egress_route: AiToolResultEgressRoute,
        rules: AiAgentRuleResolution,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<Self, AiError> {
        let correlation_id = correlation_id.into();
        if scope.kind.trim().is_empty()
            || scope.id.trim().is_empty()
            || rules.rules().target_scope() != &scope
            || provider_turns == 0
            || total_tool_calls == 0
            || correlation_id.is_empty()
            || correlation_id.len() > 1_024
            || correlation_id.chars().any(char::is_control)
            || rule_usage.provider_calls() != u64::from(provider_turns)
        {
            return Err(AiError::InvalidInput(
                "invalid subscription-wait continuation context".to_owned(),
            ));
        }
        Ok(Self {
            scope,
            correlation_id,
            result_egress_route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            delivery: None,
        })
    }

    /// Attaches the fixed-broker delivery turn the provider turn was offered,
    /// so [`OrmAiSubscriptionWaitService::register_wait`](super::OrmAiSubscriptionWaitService::register_wait) can resolve a
    /// `graphql.capabilities.execute` call that addresses a loaded generated
    /// subscription.
    ///
    /// The delivery is used only to resolve that call: the exact offered
    /// broker definition, the loaded binding, the current index and host
    /// capability policy. It is not authority. Registration then classifies
    /// the **resolved** subscription by its own fingerprint, never the
    /// broker's, and applies every check a direct subscription call gets.
    /// The session must opt in with
    /// [`crate::AiCapabilityBrokerSession::with_brokered_subscriptions`];
    /// without the delivery, or without the opt-in, a broker call is refused.
    #[must_use]
    pub fn with_capability_delivery(mut self, delivery: crate::AiCapabilityDeliveryTurn) -> Self {
        self.delivery = Some(delivery);
        self
    }
}

/// Durable proof that a run released all coordinator/provider resources and
/// entered `WaitingSubscription`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRegisteredSubscriptionWait {
    pub(super) waiter_id: AiSubscriptionWaiterId,
    pub(super) tool_call_id: AiToolCallId,
    pub(super) run_id: crate::AiRunId,
    pub(super) expires_at: OffsetDateTime,
    pub(super) waiter_fingerprint: String,
}

impl AiRegisteredSubscriptionWait {
    /// Durable waiter ID.
    pub const fn waiter_id(&self) -> AiSubscriptionWaiterId {
        self.waiter_id
    }

    /// Provider tool call completed by the eventual outcome.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Suspended run ID.
    pub const fn run_id(&self) -> crate::AiRunId {
        self.run_id
    }

    /// Exclusive timeout.
    pub const fn expires_at(&self) -> OffsetDateTime {
        self.expires_at
    }

    /// Complete immutable waiter binding fingerprint.
    pub fn waiter_fingerprint(&self) -> &str {
        &self.waiter_fingerprint
    }
}

/// Fenced claim held by one bounded subscription-source worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiSubscriptionWaitClaim {
    pub(super) waiter_id: AiSubscriptionWaiterId,
    pub(super) run_id: crate::AiRunId,
    pub(super) claim_generation: i64,
    pub(super) claim_expires_at: OffsetDateTime,
    pub(super) row_version: i64,
    pub(super) worker_id: String,
}

impl AiSubscriptionWaitClaim {
    /// Claimed waiter.
    pub const fn waiter_id(&self) -> AiSubscriptionWaiterId {
        self.waiter_id
    }

    /// Suspended run.
    pub const fn run_id(&self) -> crate::AiRunId {
        self.run_id
    }

    /// Monotonic waiter-worker fence.
    pub const fn claim_generation(&self) -> i64 {
        self.claim_generation
    }

    /// Exclusive waiter-worker claim expiry.
    pub const fn claim_expires_at(&self) -> OffsetDateTime {
        self.claim_expires_at
    }
}

/// Result of one bounded waiter-worker pass.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionWaitWorkerOutcome {
    /// No eligible waiter exists.
    Idle,
    /// The source ended or became temporarily unavailable before a safe
    /// outcome; the exact cursor remains durable and the waiter is reclaimable.
    Waiting {
        /// Waiter left eligible for a later replay-then-live pass.
        waiter_id: AiSubscriptionWaiterId,
    },
    /// One exact event/timeout/event-limit outcome was atomically adopted and
    /// the existing run was placed on its ordinary queue.
    Queued {
        /// Adopted waiter.
        waiter_id: AiSubscriptionWaiterId,
        /// Existing run now eligible for a fresh ordinary claim.
        run_id: crate::AiRunId,
    },
    /// Retention reset or indeterminate protected state closed the run through
    /// the canonical recovery-required fence.
    RecoveryRequired {
        /// Closed waiter.
        waiter_id: AiSubscriptionWaiterId,
        /// Closed run.
        run_id: crate::AiRunId,
    },
    /// Cancellation, session deletion or current-authority loss closed the
    /// waiter without a provider continuation.
    Closed {
        /// Closed waiter.
        waiter_id: AiSubscriptionWaiterId,
        /// Closed run.
        run_id: crate::AiRunId,
    },
}
