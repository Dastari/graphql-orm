use time::Duration;

use crate::AiError;

const MAXIMUM_PROVIDER_SESSION_LIFETIME: Duration = Duration::days(30);
const MAXIMUM_PROVIDER_SESSION_IDLE_TTL: Duration = Duration::days(7);
const MAXIMUM_PROVIDER_SESSION_LEASE_TTL: Duration = Duration::hours(1);
const MAXIMUM_PROVIDER_SESSION_RETRY_DELAY: Duration = Duration::days(7);

/// Deployment ceilings for durable provider sessions and cleanup workers.
///
/// These ceilings do not enable provider retention. Current rules, provider
/// capability, egress, scope retention policy, and current-principal access
/// must separately allow every create or resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderSessionLimits {
    idle_ttl: Duration,
    absolute_lifetime: Duration,
    claim_lease_ttl: Duration,
    cleanup_lease_ttl: Duration,
    maximum_retry_delay: Duration,
    maximum_retries: u32,
    maximum_candidate_scan: usize,
}

impl AiProviderSessionLimits {
    /// Creates validated provider-session hard limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless all durations are
    /// positive and within compiled ceilings, idle TTL does not exceed the
    /// absolute lifetime, the retry budget is no more
    /// than 100, and candidate scans are in `1..=256`.
    pub fn new(
        idle_ttl: Duration,
        absolute_lifetime: Duration,
        claim_lease_ttl: Duration,
        cleanup_lease_ttl: Duration,
        maximum_retry_delay: Duration,
        maximum_retries: u32,
        maximum_candidate_scan: usize,
    ) -> Result<Self, AiError> {
        if !idle_ttl.is_positive()
            || idle_ttl > MAXIMUM_PROVIDER_SESSION_IDLE_TTL
            || !absolute_lifetime.is_positive()
            || absolute_lifetime > MAXIMUM_PROVIDER_SESSION_LIFETIME
            || idle_ttl > absolute_lifetime
            || !claim_lease_ttl.is_positive()
            || claim_lease_ttl > MAXIMUM_PROVIDER_SESSION_LEASE_TTL
            || !cleanup_lease_ttl.is_positive()
            || cleanup_lease_ttl > MAXIMUM_PROVIDER_SESSION_LEASE_TTL
            || !maximum_retry_delay.is_positive()
            || maximum_retry_delay > MAXIMUM_PROVIDER_SESSION_RETRY_DELAY
            || maximum_retries > 100
            || !(1..=256).contains(&maximum_candidate_scan)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-session limits".to_owned(),
            ));
        }
        Ok(Self {
            idle_ttl,
            absolute_lifetime,
            claim_lease_ttl,
            cleanup_lease_ttl,
            maximum_retry_delay,
            maximum_retries,
            maximum_candidate_scan,
        })
    }

    /// Provider-session idle TTL, separate from a warm-process TTL.
    pub const fn idle_ttl(self) -> Duration {
        self.idle_ttl
    }

    /// Absolute provider-session lifetime.
    pub const fn absolute_lifetime(self) -> Duration {
        self.absolute_lifetime
    }

    /// Run claim lease TTL.
    pub const fn claim_lease_ttl(self) -> Duration {
        self.claim_lease_ttl
    }

    /// Cleanup worker lease TTL.
    pub const fn cleanup_lease_ttl(self) -> Duration {
        self.cleanup_lease_ttl
    }

    /// Maximum rows considered by one cleanup claim.
    pub const fn maximum_candidate_scan(self) -> usize {
        self.maximum_candidate_scan
    }

    pub(crate) const fn maximum_retry_delay(self) -> Duration {
        self.maximum_retry_delay
    }

    pub(crate) const fn maximum_retries(self) -> u32 {
        self.maximum_retries
    }
}

impl Default for AiProviderSessionLimits {
    fn default() -> Self {
        Self {
            idle_ttl: Duration::hours(1),
            absolute_lifetime: Duration::days(7),
            claim_lease_ttl: Duration::minutes(5),
            cleanup_lease_ttl: Duration::minutes(5),
            maximum_retry_delay: Duration::hours(1),
            maximum_retries: 10,
            maximum_candidate_scan: 50,
        }
    }
}
