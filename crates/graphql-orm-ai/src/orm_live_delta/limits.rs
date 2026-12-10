use time::Duration;

use crate::AiError;

/// Deployment bounds for protected provisional provider events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiLiveDeltaPersistenceLimits {
    maximum_batch_bytes: usize,
    maximum_principal_age: Duration,
}

impl AiLiveDeltaPersistenceLimits {
    /// Creates validated persistence bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless a batch is bounded to
    /// `4..=4096` UTF-8 bytes and principal freshness is positive and no more
    /// than one hour.
    pub fn new(
        maximum_batch_bytes: usize,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if !(4..=4_096).contains(&maximum_batch_bytes)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid live-delta persistence limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_batch_bytes,
            maximum_principal_age,
        })
    }

    /// Maximum protected visible batch plaintext size.
    pub const fn maximum_batch_bytes(self) -> usize {
        self.maximum_batch_bytes
    }

    /// Maximum accepted age of each freshly resolved principal.
    pub const fn maximum_principal_age(self) -> Duration {
        self.maximum_principal_age
    }
}
