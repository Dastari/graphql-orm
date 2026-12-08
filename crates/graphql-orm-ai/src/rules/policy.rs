use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use crate::{AiError, AiScope};

/// Administrative or runtime action for one hierarchical rule layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiRuleAction {
    /// Read redacted rule configuration for one exact scope.
    Read,
    /// Create or compare-and-swap an exact scope rule.
    Manage,
    /// Apply a rule during current-principal run planning.
    ResolveForRun,
}

/// Host authorization for exact rule scopes and actions.
///
/// Allowing rule resolution only permits a constraint to narrow a run. It
/// does not grant any tool, resolver, egress, provider, approval, or budget
/// authority.
#[async_trait]
pub trait AiRuleAccessPolicy: Send + Sync {
    /// Evaluates the exact current principal, scope, and action.
    async fn can_access_rule(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiRuleAction,
    ) -> bool;
}

/// Host-owned resolver for the broadest-to-most-specific rule lineage.
///
/// Scope kinds and parent relationships are application-defined. The runtime
/// validates bounds, target identity, duplicates, and tenant isolation after
/// this resolver returns. Implementations must derive user-specific layers
/// from the current principal rather than accepting a model/client-authored
/// hierarchy.
#[async_trait]
pub trait AiRuleHierarchyResolver: Send + Sync {
    /// Resolves the complete lineage ending at `target_scope`.
    ///
    /// # Errors
    ///
    /// Returns an error when current application hierarchy state cannot be
    /// resolved exactly. Callers must fail closed rather than omit a layer.
    async fn hierarchy(
        &self,
        principal: &AuthPrincipal,
        target_scope: &AiScope,
    ) -> Result<Vec<AiScope>, AiError>;
}
