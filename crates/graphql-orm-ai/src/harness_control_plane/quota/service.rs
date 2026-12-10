//! Host-owned quota service contract.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use crate::{AiError, AiScope};

use super::super::{AiHarnessDriverKind, AiHarnessInstanceId};
use super::snapshot::AiHarnessQuotaSnapshot;

/// Dedicated lightweight host-owned quota/plan-limit service.
///
/// This path returns subscription/plan quota snapshots only and must not
/// trigger session history or usage-log scans. Drivers without an upstream
/// quota interface must return `unavailable = Some(Unsupported)` honestly
/// rather than synthesizing percentages.
#[async_trait]
pub trait AiHarnessQuotaService: Send + Sync {
    /// Reads the latest quota snapshot for one harness instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on failure.
    async fn quota_snapshot(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessQuotaSnapshot, AiError>;

    /// Lists bounded quota snapshots visible to `principal` in `scope`,
    /// optionally filtered to one [`AiHarnessDriverKind`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized or another [`AiError`]
    /// on failure.
    async fn quota_snapshots(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        driver_kind: Option<AiHarnessDriverKind>,
    ) -> Result<Vec<AiHarnessQuotaSnapshot>, AiError>;
}
