//! Public configuration types, deployment limits, and shared budget constants.

use uuid::Uuid;

use crate::{AiBudgetAmounts, AiError, AiProviderEndpointPathError, AiRunState, SecretRef};

/// A pending host-only secret cleanup command. Contains no credential material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiPendingSecretCleanup {
    /// Durable command identifier.
    pub id: Uuid,
    /// Exact obsolete secret reference; never disclose this host metadata to a model.
    pub reference: SecretRef,
    /// Version required when completing the command.
    pub row_version: i64,
}

/// One bounded page of pending cleanup commands for an authorized exact scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiPendingSecretCleanupPage {
    /// Pending commands, without credential plaintext.
    pub entries: Vec<AiPendingSecretCleanup>,
    /// Cursor for the next page, if any.
    pub next_cursor: Option<String>,
}

/// Identifies a saved profile with an invalid configurable endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderProfileEndpointIssue {
    /// Profile ID.
    pub id: Uuid,
    /// Endpoint validation reason. Contains no configured URL or credentials.
    pub reason: AiProviderEndpointPathError,
}

/// Deployment hard bounds for GraphQL-managed budget policies.
///
/// GraphQL values may only narrow these ceilings. This type does not grant
/// configuration authority and does not replace the transactional provider
/// reservation limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiBudgetPolicyManagementLimits {
    maximum_ceiling: AiBudgetAmounts,
    maximum_policies_per_scope: usize,
}

impl AiBudgetPolicyManagementLimits {
    /// Creates validated deployment management bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the per-scope policy
    /// count is in `1..=100`.
    pub fn new(
        maximum_ceiling: AiBudgetAmounts,
        maximum_policies_per_scope: usize,
    ) -> Result<Self, AiError> {
        if !(1..=100).contains(&maximum_policies_per_scope) {
            return Err(AiError::InvalidConfiguration(
                "invalid budget-policy management limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_ceiling,
            maximum_policies_per_scope,
        })
    }

    /// Returns the greatest ceiling GraphQL may configure in each dimension.
    pub const fn maximum_ceiling(self) -> AiBudgetAmounts {
        self.maximum_ceiling
    }

    /// Returns the maximum number of policies for one exact scope.
    pub const fn maximum_policies_per_scope(self) -> usize {
        self.maximum_policies_per_scope
    }
}

/// Deployment hard bounds for privileged budget-reservation reclamation.
///
/// This type proves only that the deployment reviewed and enabled the surface
/// and chose how long an expired reservation must remain unresolved. It grants
/// no authority: the host still authorizes
/// [`AiConfigurationAction::ManageBudgetReclamation`](crate::AiConfigurationAction::ManageBudgetReclamation) for the exact scope and
/// the caller still needs current recent MFA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiBudgetReclamationLimits {
    minimum_expired_age: time::Duration,
    maximum_reservation_scan: usize,
}

impl AiBudgetReclamationLimits {
    /// Creates validated deployment reclamation bounds.
    ///
    /// `minimum_expired_age` is how long a reservation's `expires_at` must
    /// already have passed before it may be resolved. It exists so an
    /// in-flight provider turn whose worker is merely slow can never be
    /// charged out from underneath itself. `maximum_reservation_scan` is a
    /// deployment ceiling; the active database pagination maximum may narrow
    /// the reported window further, in which case a full page is
    /// conservatively marked truncated.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the age is positive
    /// and the bounded read window is in `1..=1000`.
    pub fn new(
        minimum_expired_age: time::Duration,
        maximum_reservation_scan: usize,
    ) -> Result<Self, AiError> {
        if !minimum_expired_age.is_positive() || !(1..=1000).contains(&maximum_reservation_scan) {
            return Err(AiError::InvalidConfiguration(
                "invalid budget reclamation limits".to_owned(),
            ));
        }
        Ok(Self {
            minimum_expired_age,
            maximum_reservation_scan,
        })
    }

    /// Returns how long an expiry must already have passed.
    pub const fn minimum_expired_age(self) -> time::Duration {
        self.minimum_expired_age
    }

    /// Returns the bounded reservation read window.
    pub const fn maximum_reservation_scan(self) -> usize {
        self.maximum_reservation_scan
    }
}

/// Bounded read window used when the deployment has not enabled reclamation.
pub(super) const DEFAULT_BUDGET_RESERVATION_SCAN: usize = 200;

/// Durable run states that can no longer reconcile their own reservation.
pub(super) const TERMINAL_RUN_STATES: [&str; 4] = [
    AiRunState::Completed.as_str(),
    AiRunState::Failed.as_str(),
    AiRunState::Cancelled.as_str(),
    AiRunState::RecoveryRequired.as_str(),
];

/// Reservation states that still hold capacity against a policy ceiling.
pub(super) const UNRESOLVED_RESERVATION_STATES: [&str; 2] = ["reserved", "uncertain"];
