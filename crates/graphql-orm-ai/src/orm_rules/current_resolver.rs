use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, ResolvedPrincipal};
use async_trait::async_trait;

use crate::{
    AiAgentRuleResolution, AiAgentRuleResolver, AiError, AiResolvedRuleSet, AiRuleDeploymentLimits,
    AiRulePolicyService, AiRunLease, AiScope,
};

/// Fresh-principal bounds for durable coordinator rule resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCurrentRuleResolverLimits {
    maximum_principal_age: time::Duration,
}

impl AiCurrentRuleResolverLimits {
    /// Creates validated current-rule resolution bounds.
    ///
    /// # Errors
    ///
    /// Returns an error unless principal freshness is positive and no more
    /// than one hour.
    pub fn new(maximum_principal_age: time::Duration) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive() || maximum_principal_age > time::Duration::hours(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid current-rule resolver limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
        })
    }

    /// Maximum accepted age of each principal resolution.
    pub const fn maximum_principal_age(self) -> time::Duration {
        self.maximum_principal_age
    }
}

async fn resolve_current_rule_principal(
    principal_resolver: &crate::principal_projection::AiCurrentPrincipalResolver,
    clock: &dyn Clock,
    limits: AiCurrentRuleResolverLimits,
    lease: &AiRunLease,
) -> Result<ResolvedPrincipal, AiError> {
    let principal = crate::principal_projection::resolve_current_reference(
        principal_resolver,
        lease.principal_reference(),
    )
    .await
    .map_err(|_| AiError::ReauthorizationFailed)?;
    let now = clock.now();
    if principal.reference() != lease.principal_reference()
        || principal.resolved_at() > now
        || now - principal.resolved_at() >= limits.maximum_principal_age
        || principal
            .reference()
            .expires_at
            .is_some_and(|expires_at| expires_at <= now)
    {
        return Err(AiError::ReauthorizationFailed);
    }
    Ok(principal)
}

/// Current-principal adapter from durable leases to hierarchical rule sets.
///
/// The adapter resolves the principal and complete rule lineage twice around
/// the decision. It returns constraint evidence only and grants no provider,
/// tool, resolver, egress, budget, or approval authority.
pub struct OrmAiCurrentRuleResolver {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    rule_service: Arc<dyn AiRulePolicyService>,
    clock: Arc<dyn Clock>,
    limits: AiCurrentRuleResolverLimits,
}

impl OrmAiCurrentRuleResolver {
    /// Creates a fail-closed durable rule resolver.
    pub fn new(
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        rule_service: Arc<dyn AiRulePolicyService>,
        clock: Arc<dyn Clock>,
        limits: AiCurrentRuleResolverLimits,
    ) -> Self {
        Self {
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            rule_service,
            clock,
            limits,
        }
    }
}

#[async_trait]
impl AiAgentRuleResolver for OrmAiCurrentRuleResolver {
    async fn resolve_rules(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let first_principal = resolve_current_rule_principal(
            self.principal_resolver.as_ref(),
            self.clock.as_ref(),
            self.limits,
            lease,
        )
        .await?;
        let first = self
            .rule_service
            .resolve_for_run(first_principal.principal(), scope.clone())
            .await?;
        let second_principal = resolve_current_rule_principal(
            self.principal_resolver.as_ref(),
            self.clock.as_ref(),
            self.limits,
            lease,
        )
        .await?;
        let second = self
            .rule_service
            .resolve_for_run(second_principal.principal(), scope.clone())
            .await?;
        if first.target_scope() != scope
            || second.target_scope() != scope
            || first.fingerprint() != second.fingerprint()
            || first_principal.reference() != second_principal.reference()
        {
            return Err(AiError::ReauthorizationFailed);
        }
        AiAgentRuleResolution::new(second, self.clock.now())
    }
}

/// Current-principal resolver for immutable deployment-only AI rules.
///
/// The resolver treats the validated [`AiRuleDeploymentLimits`] ceiling as
/// the complete effective rule set for every exact target scope. It persists
/// no hierarchy, exposes no management surface, and records an explicitly
/// empty applied-layer lineage. The current principal is rehydrated twice
/// around canonical rule construction through the same fail-closed boundary
/// used by [`OrmAiCurrentRuleResolver`].
///
/// Returned rules are constraint evidence only. They grant no provider route,
/// tool, GraphQL resolver, egress, budget, approval, credential, or resource
/// authority.
pub struct DeploymentAiCurrentRuleResolver {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    clock: Arc<dyn Clock>,
    current_principal_limits: AiCurrentRuleResolverLimits,
    deployment_rule_limits: AiRuleDeploymentLimits,
}

impl DeploymentAiCurrentRuleResolver {
    /// Creates an immutable deployment-only current-rule resolver.
    ///
    /// Both limit values must already have passed their fallible constructors.
    /// The deployment ceiling becomes the exact effective constraint set; no
    /// additional host-, client-, or model-authored rule input is accepted.
    pub fn new(
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        clock: Arc<dyn Clock>,
        current_principal_limits: AiCurrentRuleResolverLimits,
        deployment_rule_limits: AiRuleDeploymentLimits,
    ) -> Self {
        Self {
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            clock,
            current_principal_limits,
            deployment_rule_limits,
        }
    }
}

#[async_trait]
impl AiAgentRuleResolver for DeploymentAiCurrentRuleResolver {
    async fn resolve_rules(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let first_principal = resolve_current_rule_principal(
            self.principal_resolver.as_ref(),
            self.clock.as_ref(),
            self.current_principal_limits,
            lease,
        )
        .await?;
        let first = AiResolvedRuleSet::new(
            scope.clone(),
            self.deployment_rule_limits.ceiling().clone(),
            Vec::new(),
        )?;
        let second_principal = resolve_current_rule_principal(
            self.principal_resolver.as_ref(),
            self.clock.as_ref(),
            self.current_principal_limits,
            lease,
        )
        .await?;
        let second = AiResolvedRuleSet::new(
            scope.clone(),
            self.deployment_rule_limits.ceiling().clone(),
            Vec::new(),
        )?;
        if first.target_scope() != scope
            || second.target_scope() != scope
            || first.fingerprint() != second.fingerprint()
            || first_principal.reference() != second_principal.reference()
        {
            return Err(AiError::ReauthorizationFailed);
        }
        AiAgentRuleResolution::new(second, self.clock.now())
    }
}
