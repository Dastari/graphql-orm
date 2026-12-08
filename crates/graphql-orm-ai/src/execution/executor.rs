use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;

use crate::ToolExecutionError;

use super::{
    AiRegisteredToolExecutionBinding, GraphqlExecutionTarget, GraphqlRequestContext,
    ToolGraphqlRequest, ToolGraphqlResponse,
};

/// Canonical host request-context factory shared with normal HTTP/WS paths.
#[async_trait]
pub trait GraphqlRequestContextFactory: Send + Sync {
    /// Builds the complete auth, DB-auth, loader, rate-limit, request, and audit
    /// envelope for the exact server-authored request.
    ///
    /// Receiving the complete request lets remote factories bind delegated
    /// authority to the operation document, variables, projection, disclosure,
    /// run/tool identity, and audit chain before execution.
    async fn build(
        &self,
        principal: &ResolvedPrincipal,
        target: &GraphqlExecutionTarget,
        request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError>;

    /// Builds the canonical envelope with the crate-authored identity of the
    /// exact registered descriptor or generated-query capability.
    ///
    /// The default preserves existing local context factories by delegating to
    /// [`Self::build`]. Security-sensitive remote factories override this hook
    /// to bind short-lived delegated authority to `binding`. Callers cannot
    /// construct a generated binding independently of capability compilation
    /// and target-policy validation.
    async fn build_registered(
        &self,
        principal: &ResolvedPrincipal,
        target: &GraphqlExecutionTarget,
        binding: &AiRegisteredToolExecutionBinding,
        request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError> {
        let _ = binding;
        self.build(principal, target, request).await
    }
}

/// Executes a server-authored operation against the composed host schema.
#[async_trait]
pub trait AuthenticatedGraphqlExecutor: Send + Sync {
    /// Executes an admitted operation with its exact crate-authored binding.
    ///
    /// The default retains the ordinary executor. Trusted execution owners may
    /// return `RejectedBeforeExecution` only after proving no admission,
    /// dispatch, persisted work or effect for the exact invocation. A generic
    /// resolver error or an ambiguous response must retain its ordinary error.
    /// All returned rejection bindings are checked by the authenticated bridge.
    ///
    /// # Errors
    /// Returns a safe execution error or an exact trusted pre-execution refusal.
    async fn execute_registered(
        &self,
        context: GraphqlRequestContext,
        binding: &AiRegisteredToolExecutionBinding,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        let _ = binding;
        self.execute(context, request).await
    }

    /// Executes a generated delete with a transaction-bound ORM effect guard.
    /// The implementation must attach `guard.clone()` to GraphQL request data.
    /// The bridge verifies the ORM committed it; unsupported executors refuse.
    /// GraphQL authorization and the registered binding remain mandatory.
    ///
    /// # Errors
    /// Returns authorization refusal by default, or the executor's safe error.
    async fn execute_registered_with_effect_guard(
        &self,
        _context: GraphqlRequestContext,
        _binding: &AiRegisteredToolExecutionBinding,
        _request: ToolGraphqlRequest,
        _guard: graphql_orm::graphql::orm::DependentDeleteGuard,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        Err(ToolExecutionError::Authorization)
    }

    /// Executes with the canonical host request context.
    async fn execute(
        &self,
        context: GraphqlRequestContext,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError>;
}
