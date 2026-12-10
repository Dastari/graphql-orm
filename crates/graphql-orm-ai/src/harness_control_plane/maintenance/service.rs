//! Host-owned maintenance and reviewed self-update service trait.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use crate::{AiError, AiScope};

use super::super::AiHarnessInstanceId;
use super::advisory::AiHarnessUpdateAdvisory;
use super::outcome::AiHarnessUpdateOutcome;
#[cfg(doc)]
use super::plan::AiHarnessUpdateArgvPlan;

/// Host-owned maintenance and update service for AI harness instances.
///
/// Implementations must:
/// 1. Authorize [`super::AiHarnessControlPlaneAction::ReadUpdateAdvisory`] for
///    [`Self::check_update`] and admin-gated
///    [`super::AiHarnessControlPlaneAction::ApplyUpdate`] for
///    [`Self::apply_update`];
/// 2. Serialize `apply_update` under a per-instance single-flight lock (see
///    [`super::AiHarnessInstanceLockRegistry`]);
/// 3. Execute only a fixed reviewed [`AiHarnessUpdateArgvPlan`] without a
///    shell and never accept user-supplied commands or arguments;
/// 4. Re-probe version and binary SHA-256 before returning
///    [`AiHarnessUpdateOutcome`].
#[async_trait]
pub trait AiHarnessMaintenanceService: Send + Sync {
    /// Inspects current/latest version and install origin for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on probe failure.
    async fn check_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateAdvisory, AiError>;

    /// Executes the host's reviewed auto-update plan for one instance under
    /// admin authorization and a single-flight per-instance lock.
    ///
    /// Accepts no user-supplied command, executable, or arguments.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::Conflict`]
    /// when another update or credential mutation is already running on the
    /// instance, [`AiError::InvalidConfiguration`] when the install origin is
    /// manual-only or post-update verification fails, or another [`AiError`]
    /// on failure.
    async fn apply_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateOutcome, AiError>;
}
