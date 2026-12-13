//! Configuration windows and operational limits for OpenAI background execution.

use time::Duration;

use crate::AiError;

pub(in crate::orm_background) const MAXIMUM_TEMPORARY_RESPONSE_WINDOW: Duration =
    Duration::minutes(10);
pub(in crate::orm_background) const MAXIMUM_STORED_RESPONSE_WINDOW: Duration = Duration::days(30);
const MAXIMUM_RECONCILIATION_LEASE_TTL: Duration = Duration::minutes(5);
const MAXIMUM_RECONCILIATION_RETRY_DELAY: Duration = Duration::hours(1);
const MAXIMUM_BACKGROUND_RETRIEVAL_BYTES: usize = 64 * 1024 * 1024;
const MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS: usize = 4_096;
const MAXIMUM_BACKGROUND_RETRIEVAL_TIMEOUT: Duration = Duration::minutes(5);
pub(in crate::orm_background) const MAXIMUM_BACKGROUND_PRINCIPAL_AGE: Duration = Duration::hours(1);

/// Deployment-reviewed OpenAI response-availability windows used to capture a
/// fixed terminal-reconciliation deadline.
///
/// These windows are deliberately shorter than or equal to OpenAI's documented
/// provider-side application-state periods. They are availability limits, not
/// authorization to retain or disclose provider output. The exact
/// `provider_response` egress and retention proof remains mandatory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiOpenAiBackgroundReconciliationWindows {
    temporary_response: Duration,
    stored_response: Duration,
}

impl AiOpenAiBackgroundReconciliationWindows {
    /// Creates fixed response-availability windows for new submissions.
    ///
    /// The temporary window applies when the acknowledgement reports
    /// `store: false`; the stored window applies to `store: true`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both windows are at
    /// least one second and do not exceed the compiled ten-minute temporary
    /// and thirty-day stored-response ceilings.
    pub fn new(temporary_response: Duration, stored_response: Duration) -> Result<Self, AiError> {
        if temporary_response < Duration::SECOND
            || temporary_response > MAXIMUM_TEMPORARY_RESPONSE_WINDOW
            || stored_response < Duration::SECOND
            || stored_response > MAXIMUM_STORED_RESPONSE_WINDOW
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background reconciliation windows".to_owned(),
            ));
        }
        Ok(Self {
            temporary_response,
            stored_response,
        })
    }

    pub(in crate::orm_background) fn for_storage(self, stored: bool) -> Duration {
        if stored {
            self.stored_response
        } else {
            self.temporary_response
        }
    }
}

impl Default for AiOpenAiBackgroundReconciliationWindows {
    fn default() -> Self {
        Self {
            temporary_response: Duration::minutes(5),
            stored_response: Duration::days(29),
        }
    }
}

/// Deployment-owned bounds for durable OpenAI background reconciliation
/// claims.
///
/// These limits bound database scans, lease lifetimes, nonterminal retry
/// scheduling, and serialization retries. They do not authorize provider
/// retrieval or extend a submission's immutable response-availability
/// deadline.
///
/// The maximum retry delay is also how long claims and expiry leave a
/// submission with a stored defect alone before they check it again.
///
/// Give every worker of one store the same limits. A submission with more
/// retries than a worker allows is a stored defect to that worker, which
/// postpones it for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiOpenAiBackgroundReconciliationLimits {
    pub(in crate::orm_background) lease_ttl: Duration,
    pub(in crate::orm_background) maximum_retry_delay: Duration,
    pub(in crate::orm_background) maximum_candidate_scan: usize,
    pub(in crate::orm_background) maximum_retries: u32,
    pub(in crate::orm_background) maximum_transaction_retries: usize,
}

impl AiOpenAiBackgroundReconciliationLimits {
    /// Creates validated background reconciliation worker limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the lease and retry
    /// delay are at least one second and no greater than five minutes and one
    /// hour respectively, the candidate scan is within `1..=256`, the retry
    /// ceiling is at most 100, and transaction retries are at most 16.
    pub fn new(
        lease_ttl: Duration,
        maximum_retry_delay: Duration,
        maximum_candidate_scan: usize,
        maximum_retries: u32,
        maximum_transaction_retries: usize,
    ) -> Result<Self, AiError> {
        if lease_ttl < Duration::SECOND
            || lease_ttl > MAXIMUM_RECONCILIATION_LEASE_TTL
            || maximum_retry_delay < Duration::SECOND
            || maximum_retry_delay > MAXIMUM_RECONCILIATION_RETRY_DELAY
            || !(1..=256).contains(&maximum_candidate_scan)
            || maximum_retries > 100
            || maximum_transaction_retries > 16
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background reconciliation limits".to_owned(),
            ));
        }
        Ok(Self {
            lease_ttl,
            maximum_retry_delay,
            maximum_candidate_scan,
            maximum_retries,
            maximum_transaction_retries,
        })
    }

    /// Returns the lifetime of each newly issued or renewed claim.
    pub const fn lease_ttl(&self) -> Duration {
        self.lease_ttl
    }

    /// Returns the maximum submissions without an earlier failure that one claim
    /// or expiry pass considers. It considers at most as many that failed an
    /// earlier check and are due for another.
    pub const fn maximum_candidate_scan(&self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiOpenAiBackgroundReconciliationLimits {
    fn default() -> Self {
        Self {
            lease_ttl: Duration::minutes(1),
            maximum_retry_delay: Duration::minutes(5),
            maximum_candidate_scan: 64,
            maximum_retries: 16,
            maximum_transaction_retries: 8,
        }
    }
}

/// Deployment-owned bounds for one exact OpenAI background response GET.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiOpenAiBackgroundRetrievalLimits {
    pub(in crate::orm_background) maximum_response_bytes: usize,
    pub(in crate::orm_background) maximum_visible_bytes: usize,
    pub(in crate::orm_background) maximum_output_items: usize,
    pub(in crate::orm_background) maximum_content_items: usize,
    pub(in crate::orm_background) maximum_request_timeout: Duration,
    pub(in crate::orm_background) maximum_principal_age: Duration,
}

impl AiOpenAiBackgroundRetrievalLimits {
    /// Creates fixed response, normalization, transport, and authority bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless byte bounds are
    /// positive and at most 64 MiB, visible bytes do not exceed the full body,
    /// item counts are within `1..=4096`, request timeout is at most five
    /// minutes, and principal age is at most one hour.
    pub fn new(
        maximum_response_bytes: usize,
        maximum_visible_bytes: usize,
        maximum_output_items: usize,
        maximum_content_items: usize,
        maximum_request_timeout: Duration,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if maximum_response_bytes == 0
            || maximum_response_bytes > MAXIMUM_BACKGROUND_RETRIEVAL_BYTES
            || maximum_visible_bytes == 0
            || maximum_visible_bytes > maximum_response_bytes
            || !(1..=MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS).contains(&maximum_output_items)
            || !(1..=MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS).contains(&maximum_content_items)
            || maximum_request_timeout <= Duration::ZERO
            || maximum_request_timeout > MAXIMUM_BACKGROUND_RETRIEVAL_TIMEOUT
            || maximum_principal_age <= Duration::ZERO
            || maximum_principal_age > MAXIMUM_BACKGROUND_PRINCIPAL_AGE
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background retrieval limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_response_bytes,
            maximum_visible_bytes,
            maximum_output_items,
            maximum_content_items,
            maximum_request_timeout,
            maximum_principal_age,
        })
    }
}

impl Default for AiOpenAiBackgroundRetrievalLimits {
    fn default() -> Self {
        Self {
            maximum_response_bytes: MAXIMUM_BACKGROUND_RETRIEVAL_BYTES,
            maximum_visible_bytes: MAXIMUM_BACKGROUND_RETRIEVAL_BYTES,
            maximum_output_items: MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS,
            maximum_content_items: MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS,
            maximum_request_timeout: Duration::seconds(30),
            maximum_principal_age: Duration::minutes(5),
        }
    }
}
