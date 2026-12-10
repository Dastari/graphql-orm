//! Current-principal hierarchical-rule resolution boundary for one run.

use async_trait::async_trait;

use crate::{AiAgentRuleResolution, AiError, AiRunLease, AiScope};

/// Fresh current-principal hierarchical-rule resolution for one run boundary.
///
/// Implementations must rehydrate the lease principal and resolve the complete
/// host-authored hierarchy. A result narrows planning only and never grants
/// provider, tool, resolver, egress, budget, or approval authority.
#[async_trait]
pub trait AiAgentRuleResolver: Send + Sync {
    /// Resolves current rules for the exact fenced lease and target scope.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale principal state, scope mismatch,
    /// incomplete/unauthorized hierarchy, or persistence ambiguity.
    async fn resolve_rules(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError>;
}
