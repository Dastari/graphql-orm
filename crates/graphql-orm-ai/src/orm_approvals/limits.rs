use time::Duration;

use crate::AiError;

#[cfg(doc)]
use super::wait_policy::AiApprovalWaitReconciliationLimits;

/// Default cap on the lifetime of one approval: 24 hours from its creation.
///
/// A host changes it with [`AiApprovalServiceLimits::new`], up to
/// [`AI_APPROVAL_LIFETIME_CEILING`].
pub const AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME: Duration = Duration::hours(24);

/// Largest approval-lifetime cap a host may configure: seven days.
///
/// An approval is a one-shot authorization of one previewed action. The
/// preview and its resource versions go stale, so no configuration may keep
/// an approval decidable for longer than this.
pub const AI_APPROVAL_LIFETIME_CEILING: Duration = Duration::days(7);

/// Deployment-owned approval freshness, lifetime, and preview bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApprovalServiceLimits {
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_approval_lifetime: Duration,
}

impl AiApprovalServiceLimits {
    /// Creates validated approval-service limits.
    ///
    /// `maximum_approval_lifetime` caps the expiry a new approval may be
    /// given, measured from the moment it is requested. A request for a later
    /// expiry is refused. The default is
    /// [`AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME`]. The cap is applied when an
    /// approval is requested: an approval that is already pending keeps its
    /// recorded expiry, and
    /// [`AiApprovalWaitReconciliationLimits::maximum_pending_duration`]
    /// separately closes waits by age.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both durations are
    /// positive and the approval lifetime is at most
    /// [`AI_APPROVAL_LIFETIME_CEILING`].
    pub fn new(
        maximum_principal_age: Duration,
        maximum_approval_lifetime: Duration,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || !maximum_approval_lifetime.is_positive()
            || maximum_approval_lifetime > AI_APPROVAL_LIFETIME_CEILING
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-service limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_approval_lifetime,
        })
    }

    /// Configured cap on the lifetime of one approval.
    pub const fn maximum_approval_lifetime(&self) -> Duration {
        self.maximum_approval_lifetime
    }
}

impl Default for AiApprovalServiceLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::seconds(60),
            maximum_approval_lifetime: AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME,
        }
    }
}
