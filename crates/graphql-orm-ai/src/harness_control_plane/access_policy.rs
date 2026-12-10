use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{AiError, AiScope};

use super::identity::AiHarnessInstanceId;
#[cfg(doc)]
use super::identity::AiHarnessUsageAccess;

/// Control-plane action evaluated by the host's harness access policy.
///
/// Non-exhaustive: future phases may add distinct control-plane actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiHarnessControlPlaneAction {
    /// List installed/configured harness instances.
    ReadDiscovery,
    /// Change an instance's [`AiHarnessUsageAccess`] consent state.
    ManageUsageAccess,
    /// Read a harness instance's model and option catalog.
    ReadModelCatalog,
    /// Check version and update advisories for a harness instance.
    ReadUpdateAdvisory,
    /// Execute a reviewed update argv plan for a harness instance (admin only).
    ApplyUpdate,
    /// Read redacted account status and status-only auth-flow state.
    ///
    /// Does **not** authorize viewing live sign-in material (browser auth URLs,
    /// device `user_code`s, credential prompts, or terminal excerpts); those
    /// require [`Self::ManageAccountAuth`].
    ReadAccountStatus,
    /// Start, advance, cancel, sign out of, or view live interactive sign-in
    /// material for a harness authentication flow.
    ManageAccountAuth,
    /// Read lightweight quota/plan-limit snapshots and pooled capacity.
    ReadQuota,
}

/// Host-owned authorization policy for AI harness control-plane operations.
///
/// Implementations must fail closed on unknown actions, unknown scopes, or
/// authorization-dependency errors. Allowing a control-plane action never
/// grants provider execution, data egress, or application-tool authority.
///
/// # Scope-level (`None`) vs. per-instance (`Some`) checks
///
/// - When `instance_id` is `None`, the caller is requesting scope-level
///   permission to invoke a list or aggregate query (`aiHarnesses` with
///   [`AiHarnessControlPlaneAction::ReadDiscovery`], or `aiHarnessQuotas` and
///   `aiHarnessPooledQuota` with [`AiHarnessControlPlaneAction::ReadQuota`]).
///   Returning `false` refuses the query with [`AiError::Forbidden`] before
///   the underlying service is invoked.
/// - Returning `true` for `None` grants only entry to the list query: the
///   GraphQL list resolvers subsequently call `can_access_harness` again with
///   `Some(&instance_id)` for every returned instance and drop any denied rows
///   before validation or quota pooling.
/// - Hosts enforcing per-instance grants should allow `None` only for
///   principals permitted to list within `scope` and enforce the exact
///   per-instance check when `instance_id` is `Some(_)`. Hosts that forbid
///   scope-level listing altogether should return `false` for `None`.
#[async_trait]
pub trait AiHarnessControlPlaneAccessPolicy: Send + Sync {
    /// Returns whether `principal` may perform `action` within `scope`, either
    /// at scope level (`instance_id == None`, gating entry to list and pooled
    /// queries) or for one specific harness instance
    /// (`instance_id == Some(_)`).
    ///
    /// List resolvers (`aiHarnesses`, `aiHarnessQuotas`,
    /// `aiHarnessPooledQuota`) first check `instance_id == None` to authorize
    /// scope-level listing, then check `Some(&instance_id)` for every returned
    /// instance and drop denied rows before validation or pooling.
    async fn can_access_harness(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        instance_id: Option<&AiHarnessInstanceId>,
        action: AiHarnessControlPlaneAction,
    ) -> bool;
}

/// Fail-closed default harness control-plane access policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllAiHarnessControlPlaneAccessPolicy;

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for DenyAllAiHarnessControlPlaneAccessPolicy {
    async fn can_access_harness(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _instance_id: Option<&AiHarnessInstanceId>,
        _action: AiHarnessControlPlaneAction,
    ) -> bool {
        false
    }
}

/// Evaluates [`AiHarnessControlPlaneAccessPolicy`] and maps denial to
/// [`AiError::Forbidden`].
///
/// # Errors
///
/// Returns [`AiError::Forbidden`] whenever the policy returns `false`.
pub async fn authorize_harness_control_plane_action(
    policy: &dyn AiHarnessControlPlaneAccessPolicy,
    principal: &AuthPrincipal,
    scope: &AiScope,
    instance_id: Option<&AiHarnessInstanceId>,
    action: AiHarnessControlPlaneAction,
) -> Result<(), AiError> {
    if policy
        .can_access_harness(principal, scope, instance_id, action)
        .await
    {
        Ok(())
    } else {
        Err(AiError::Forbidden)
    }
}
