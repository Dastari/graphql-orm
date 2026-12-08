use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agql_auth::{Clock, ResolvedPrincipal};
use async_trait::async_trait;
use uuid::Uuid;

use crate::{
    AiRegisteredToolExecutionBinding, AiToolOperationKind, AuthenticatedGraphqlExecutor,
    GraphqlExecutionTarget, GraphqlRequestContext, GraphqlRequestContextFactory,
    ToolExecutionError, ToolGraphqlRequest, ToolGraphqlResponse,
};

use super::authority::{
    AiRemoteGraphqlAuthority, AiRemoteGraphqlAuthorityIssuer, AiRemoteGraphqlTransport,
};
use super::delegation::AiRemoteGraphqlDelegationRequest;
use super::policy::{AiRemoteGraphqlExecutionLimits, AiRemoteGraphqlOperationPolicy};

struct AiRemoteGraphqlRequestContext {
    adapter_id: Uuid,
    target: GraphqlExecutionTarget,
    registered: AiRegisteredToolExecutionBinding,
    authority: AiRemoteGraphqlAuthority,
    mutation_consumed: AtomicBool,
}

/// Canonical request-context factory and executor for private remote GraphQL
/// targets.
///
/// Use the same adapter as both [`GraphqlRequestContextFactory`] and
/// [`AuthenticatedGraphqlExecutor`]. The authenticated bridge still rehydrates
/// current principal/tool policy first. This adapter then mints a fresh exact
/// delegated credential and consumes it only through the private logical-route
/// transport.
#[derive(Clone)]
pub struct AiRemoteAuthenticatedGraphqlAdapter {
    adapter_id: Uuid,
    issuer: Arc<dyn AiRemoteGraphqlAuthorityIssuer>,
    transport: Arc<dyn AiRemoteGraphqlTransport>,
    clock: Arc<dyn Clock>,
    limits: AiRemoteGraphqlExecutionLimits,
    operation_policy: AiRemoteGraphqlOperationPolicy,
}

impl AiRemoteAuthenticatedGraphqlAdapter {
    /// Creates a private remote GraphQL adapter.
    pub fn new(
        issuer: Arc<dyn AiRemoteGraphqlAuthorityIssuer>,
        transport: Arc<dyn AiRemoteGraphqlTransport>,
        clock: Arc<dyn Clock>,
        limits: AiRemoteGraphqlExecutionLimits,
    ) -> Self {
        Self {
            adapter_id: Uuid::new_v4(),
            issuer,
            transport,
            clock,
            limits,
            operation_policy: AiRemoteGraphqlOperationPolicy::QueriesOnly,
        }
    }

    /// Configures the operation ceiling for this adapter instance.
    ///
    /// Enabling mutations does not grant execution or approval authority. The
    /// issuer must independently authorize the exact operation and the runtime
    /// must retain its durable mutation and approval fences. Changing policy
    /// creates a new adapter identity, invalidating previously built contexts.
    /// Mutation contexts permit at most one transport attempt, including when
    /// cloned; transport failure or cancellation never makes them reusable.
    pub fn with_operation_policy(mut self, policy: AiRemoteGraphqlOperationPolicy) -> Self {
        self.operation_policy = policy;
        self.adapter_id = Uuid::new_v4();
        self
    }
}

#[async_trait]
impl GraphqlRequestContextFactory for AiRemoteAuthenticatedGraphqlAdapter {
    async fn build(
        &self,
        _principal: &ResolvedPrincipal,
        _target: &GraphqlExecutionTarget,
        _request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError> {
        Err(ToolExecutionError::RequestContext)
    }

    async fn build_registered(
        &self,
        principal: &ResolvedPrincipal,
        target: &GraphqlExecutionTarget,
        registered: &AiRegisteredToolExecutionBinding,
        request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError> {
        let now = self.clock.now();
        if principal.resolved_at() > now
            || now - principal.resolved_at() >= self.limits.maximum_principal_age()
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(ToolExecutionError::Reauthorization);
        }
        let maximum_expiry = now
            .checked_add(self.limits.authority_lifetime())
            .ok_or(ToolExecutionError::Authorization)?;
        let freshness_expiry = principal
            .resolved_at()
            .checked_add(self.limits.maximum_principal_age())
            .ok_or(ToolExecutionError::Authorization)?;
        let maximum_expiry = maximum_expiry.min(freshness_expiry);
        let expires_at = principal
            .reference()
            .expires_at
            .map_or(maximum_expiry, |principal_expiry| {
                principal_expiry.min(maximum_expiry)
            });
        let delegation = AiRemoteGraphqlDelegationRequest::build(
            principal,
            target,
            registered,
            request,
            expires_at,
            self.operation_policy,
        )?;
        let authority = self
            .issuer
            .issue_for_request(principal, &delegation, request)
            .await?;
        let after_issuance = self.clock.now();
        if authority.request() != &delegation
            || authority.request().expires_at() <= after_issuance
            || authority.request().expires_at() > expires_at
        {
            return Err(ToolExecutionError::Authorization);
        }
        Ok(GraphqlRequestContext::new(AiRemoteGraphqlRequestContext {
            adapter_id: self.adapter_id,
            target: target.clone(),
            registered: registered.clone(),
            authority,
            mutation_consumed: AtomicBool::new(false),
        }))
    }
}

#[async_trait]
impl AuthenticatedGraphqlExecutor for AiRemoteAuthenticatedGraphqlAdapter {
    async fn execute(
        &self,
        context: GraphqlRequestContext,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        let context = context
            .downcast_ref::<AiRemoteGraphqlRequestContext>()
            .ok_or(ToolExecutionError::RequestContext)?;
        if context.adapter_id != self.adapter_id
            || self.clock.now() >= context.authority.request().expires_at()
            || !context.authority.request().matches(
                &context.target,
                &context.registered,
                &request,
                self.operation_policy,
            )?
        {
            return Err(ToolExecutionError::Authorization);
        }
        // A request context is cloneable. Claim mutation transport once before
        // awaiting it, and never reset on cancellation, failure, or uncertainty.
        if context.registered.operation_kind() == AiToolOperationKind::Mutation
            && context.mutation_consumed.swap(true, Ordering::AcqRel)
        {
            return Err(ToolExecutionError::Authorization);
        }
        self.transport
            .execute(&context.target, &context.authority, request)
            .await
    }
}
