use time::Duration;

use crate::{AiError, AiProposalId, AiRunLease};

/// Deployment-owned hard limits for proposal persistence and reauthorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProposalServiceLimits {
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_lifetime: Duration,
    pub(super) maximum_source_references: usize,
}

impl AiProposalServiceLimits {
    /// Creates validated proposal-service bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless principal age and
    /// proposal lifetime are positive and source references are within
    /// `1..=10_000`.
    pub fn new(
        maximum_principal_age: Duration,
        maximum_lifetime: Duration,
        maximum_source_references: usize,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || !maximum_lifetime.is_positive()
            || !(1..=10_000).contains(&maximum_source_references)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid proposal-service limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_lifetime,
            maximum_source_references,
        })
    }
}

impl Default for AiProposalServiceLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::seconds(60),
            maximum_lifetime: Duration::days(90),
            maximum_source_references: 1_000,
        }
    }
}

/// Result of a fenced proposal append.
#[derive(Clone, Debug)]
pub struct AiPersistedProposal {
    pub(super) proposal_id: AiProposalId,
    pub(super) lease: AiRunLease,
}

impl AiPersistedProposal {
    /// Persisted proposal identifier.
    pub const fn proposal_id(&self) -> AiProposalId {
        self.proposal_id
    }

    /// Renewed run lease. The caller must discard its previous lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result and returns the renewed lease.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}
