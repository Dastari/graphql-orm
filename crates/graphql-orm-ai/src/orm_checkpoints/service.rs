//! Coordinator checkpoint service definition and shared custody helpers.

use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, ResolvedPrincipal};

use super::types::AiCoordinatorCheckpointLimits;
use crate::{
    AiAccessPolicy, AiAgentRuleResolver, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtector, AiError, AiRunLease, AiScope,
    AiSessionAction, ContentProtectionContext, OrmAiRunService, ProtectedContentEnvelope,
};

/// ORM-backed protected checkpoint writer for completed provider turns and
/// exact model-visible read-only tool batches.
///
/// Checkpoints are append-only and update the run's latest checkpoint through
/// the same current row-version fence. Provider usage must already be
/// authoritatively committed. Tool-batch checkpoints additionally verify every
/// referenced protected tool row and its egress decision in that transaction.
/// Provider-retained and bounded stateless records make later adoption review
/// possible. This writer alone never authorizes a new generation to resume:
/// the adopter must reopen and validate every current and historical durable
/// proof under current authority first.
pub struct OrmAiCoordinatorCheckpointService {
    pub(super) run_service: OrmAiRunService,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    pub(super) rule_resolver: Arc<dyn AiAgentRuleResolver>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiCoordinatorCheckpointLimits,
}

impl OrmAiCoordinatorCheckpointService {
    /// Creates a protected fenced coordinator-checkpoint service.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        rule_resolver: Arc<dyn AiAgentRuleResolver>,
        clock: Arc<dyn Clock>,
        limits: AiCoordinatorCheckpointLimits,
    ) -> Self {
        Self {
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            access_policy,
            protection_policy,
            content_protector,
            rule_resolver,
            clock,
            limits,
        }
    }

    pub(super) async fn current_policy(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(ResolvedPrincipal, AiContentProtectionPolicy), AiError> {
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            lease.principal_reference(),
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if principal.resolved_at() > now
            || now - principal.resolved_at() >= self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .access_policy
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_session(
                    principal.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let policy = self
            .protection_policy
            .resolve(principal.principal(), scope)
            .await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok((principal, policy))
    }

    pub(super) async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    pub(super) async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.content_protector
            .open(policy, &context, &envelope)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })
    }
}
