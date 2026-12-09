//! Deployment bounds for owner cancellation and current-principal freshness.

use time::Duration;

use crate::AiError;

const MAXIMUM_ACTIVE_TOOL_CALLS_HARD_LIMIT: usize = 256;

/// Deployment bounds for owner cancellation and current-principal freshness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRunCancellationLimits {
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_active_tool_calls: usize,
}

impl AiRunCancellationLimits {
    /// Creates validated cancellation bounds.
    pub fn new(
        maximum_principal_age: Duration,
        maximum_active_tool_calls: usize,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
            || !(1..=MAXIMUM_ACTIVE_TOOL_CALLS_HARD_LIMIT).contains(&maximum_active_tool_calls)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid run cancellation limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_active_tool_calls,
        })
    }
}

impl Default for AiRunCancellationLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::minutes(5),
            maximum_active_tool_calls: 64,
        }
    }
}
