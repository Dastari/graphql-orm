use time::Duration;

use crate::AiError;

const DEFAULT_MAXIMUM_BODY_BYTES: usize = 64 * 1024;
const HARD_MAXIMUM_BODY_BYTES: usize = 1024 * 1024;
const DEFAULT_TIMESTAMP_TOLERANCE_SECONDS: i64 = 300;
const MAXIMUM_TIMESTAMP_TOLERANCE_SECONDS: i64 = 900;

/// Deployment bounds for OpenAI webhook verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenAiWebhookVerifierLimits {
    maximum_body_bytes: usize,
    timestamp_tolerance: Duration,
}

impl OpenAiWebhookVerifierLimits {
    /// Creates bounded body and replay-window limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the body limit is in
    /// `64..=1 MiB` and timestamp tolerance is positive and no more than
    /// fifteen minutes.
    pub fn new(maximum_body_bytes: usize, timestamp_tolerance: Duration) -> Result<Self, AiError> {
        if !(64..=HARD_MAXIMUM_BODY_BYTES).contains(&maximum_body_bytes)
            || !timestamp_tolerance.is_positive()
            || timestamp_tolerance > Duration::seconds(MAXIMUM_TIMESTAMP_TOLERANCE_SECONDS)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI webhook verification limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_body_bytes,
            timestamp_tolerance,
        })
    }

    /// Maximum exact raw request-body bytes accepted for verification.
    pub const fn maximum_body_bytes(self) -> usize {
        self.maximum_body_bytes
    }

    /// Maximum accepted delivery timestamp skew in either direction.
    pub const fn timestamp_tolerance(self) -> Duration {
        self.timestamp_tolerance
    }
}

impl Default for OpenAiWebhookVerifierLimits {
    fn default() -> Self {
        Self {
            maximum_body_bytes: DEFAULT_MAXIMUM_BODY_BYTES,
            timestamp_tolerance: Duration::seconds(DEFAULT_TIMESTAMP_TOLERANCE_SECONDS),
        }
    }
}
