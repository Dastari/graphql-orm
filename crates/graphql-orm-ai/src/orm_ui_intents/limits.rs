use time::Duration;

use crate::AiError;

/// Deployment bounds for durable UI-intent extraction and persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiUiIntentDeliveryLimits {
    pub(super) maximum_envelope_bytes: usize,
    pub(super) maximum_principal_age: Duration,
}

impl AiUiIntentDeliveryLimits {
    /// Creates validated delivery bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the provider envelope
    /// limit is in `128..=1 MiB` and principal freshness is positive and no
    /// more than one hour.
    pub fn new(
        maximum_envelope_bytes: usize,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if !(128..=1024 * 1024).contains(&maximum_envelope_bytes)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid UI intent delivery limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_envelope_bytes,
            maximum_principal_age,
        })
    }

    /// Maximum complete visible JSON envelope bytes.
    pub const fn maximum_envelope_bytes(self) -> usize {
        self.maximum_envelope_bytes
    }

    /// Maximum accepted age of each freshly resolved principal.
    pub const fn maximum_principal_age(self) -> Duration {
        self.maximum_principal_age
    }
}

impl Default for AiUiIntentDeliveryLimits {
    fn default() -> Self {
        Self {
            maximum_envelope_bytes: 256 * 1024,
            maximum_principal_age: Duration::minutes(5),
        }
    }
}
