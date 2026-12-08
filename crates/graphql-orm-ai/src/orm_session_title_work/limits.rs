use time::Duration;

use crate::AiError;

/// Deployment hard limits for durable title workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSessionTitleWorkLimits {
    pub(super) lease_ttl: Duration,
    pub(super) maximum_retry_delay: Duration,
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_candidate_scan: usize,
    pub(super) maximum_retries: u32,
    pub(super) maximum_transaction_retries: usize,
    pub(super) maximum_title_bytes: usize,
    pub(super) maximum_message_bytes: usize,
}

impl AiSessionTitleWorkLimits {
    /// Creates validated deployment-owned title-work limits.
    ///
    /// # Errors
    ///
    /// Returns an error unless durations are positive and bounded, candidate
    /// scans are in `1..=256`, retries are at most 100, serialization retries
    /// are at most 16, titles are in `1..=4096` bytes, and opened first
    /// messages are in `1..=1 MiB` bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        lease_ttl: Duration,
        maximum_retry_delay: Duration,
        maximum_principal_age: Duration,
        maximum_candidate_scan: usize,
        maximum_retries: u32,
        maximum_transaction_retries: usize,
        maximum_title_bytes: usize,
        maximum_message_bytes: usize,
    ) -> Result<Self, AiError> {
        if !lease_ttl.is_positive()
            || lease_ttl > Duration::hours(1)
            || !maximum_retry_delay.is_positive()
            || maximum_retry_delay > Duration::days(7)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
            || !(1..=256).contains(&maximum_candidate_scan)
            || maximum_retries > 100
            || maximum_transaction_retries > 16
            || !(1..=4096).contains(&maximum_title_bytes)
            || !(1..=1024 * 1024).contains(&maximum_message_bytes)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session-title work limits".to_owned(),
            ));
        }
        Ok(Self {
            lease_ttl,
            maximum_retry_delay,
            maximum_principal_age,
            maximum_candidate_scan,
            maximum_retries,
            maximum_transaction_retries,
            maximum_title_bytes,
            maximum_message_bytes,
        })
    }

    /// Exact duration of every new or renewed lease.
    pub const fn lease_ttl(self) -> Duration {
        self.lease_ttl
    }

    /// Maximum rows considered by one bounded claim pass.
    pub const fn maximum_candidate_scan(self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiSessionTitleWorkLimits {
    fn default() -> Self {
        Self {
            lease_ttl: Duration::minutes(5),
            maximum_retry_delay: Duration::hours(1),
            maximum_principal_age: Duration::minutes(5),
            maximum_candidate_scan: 50,
            maximum_retries: 5,
            maximum_transaction_retries: 4,
            maximum_title_bytes: 256,
            maximum_message_bytes: 256 * 1024,
        }
    }
}
