use async_trait::async_trait;

use crate::provider::ProviderError;

use super::{ProviderDynamicToolCall, ProviderDynamicToolResult, ProviderInvalidDynamicToolCall};

/// Typed in-flight bridge for an experimental provider-native application
/// tool request.
///
/// Implementations belong to the coordinator boundary. They must recheck the
/// exact run fence, cancellation, current principal, current rules, registered
/// descriptor, resolver authorization, result disclosure, and result egress
/// before returning. A provider adapter must never implement this trait using
/// direct GraphQL, database, shell, MCP, URL, or credential access.
#[async_trait]
pub trait ProviderDynamicToolResponder: Send + Sync {
    /// Executes and persists one exact request through the coordinator.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when the request is denied,
    /// cancelled, stale, ambiguous, or cannot be returned safely.
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError>;

    /// Revalidates the exact retained result immediately before adapter transport. Adapters must
    /// await this after callback completion and before encoding/sending protected image content.
    /// The compatibility default admits ordinary text only; images require the owning coordinator.
    /// This never executes a tool, renews retention or allocates another effect reservation.
    ///
    /// # Errors
    /// Returns a safe error for revoked/cancelled/stale disclosure or unavailable source evidence.
    async fn authorize_delivery(
        &self,
        result: &ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        if result.images().is_empty() && !result.requires_source_delivery() {
            Ok(())
        } else {
            Err(ProviderError::Rejected)
        }
    }

    /// Persists a schema-invalid request without executing its tool.
    ///
    /// The returned correction envelope must pass current authorization,
    /// cancellation, budget, audit and egress checks. The default denies it.
    ///
    /// # Errors
    /// Returns a safe error when durable rejection is unavailable or uncertain.
    async fn reject_invalid_arguments(
        &self,
        _call: ProviderInvalidDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        Err(ProviderError::Rejected)
    }
}
