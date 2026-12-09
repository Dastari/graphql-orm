//! Deployment bounds for owner disposition and current-principal freshness.

use time::Duration;

use crate::AiError;

/// Deployment bounds for owner disposition and current-principal freshness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRunDispositionLimits {
    pub(super) maximum_principal_age: Duration,
}

impl AiRunDispositionLimits {
    /// Creates validated disposition bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for a non-positive or
    /// longer-than-one-hour principal age.
    pub fn new(maximum_principal_age: Duration) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive() || maximum_principal_age > Duration::hours(1) {
            return Err(AiError::InvalidConfiguration(
                "invalid run disposition limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
        })
    }
}

impl Default for AiRunDispositionLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::minutes(5),
        }
    }
}
