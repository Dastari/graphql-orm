use std::sync::Arc;

use agql_auth::{Clock, ResolvedPrincipal};

use super::limits::AiLiveDeltaPersistenceLimits;
use crate::{
    AiContentProtectionPolicy, AiError, AiRunLease, AiRuntime, AiScope, AiSessionAction,
    ContentProtectionContext, OrmAiRunService,
};

/// ORM-backed protected sink for cursor-addressable provisional visible
/// provider output.
///
/// Every batch independently rehydrates the current principal, checks scope
/// and session write access, protects the plaintext, rechecks policy drift,
/// and commits through a serializable transaction that validates the current
/// run fence and exact uncertain provider budget. It does not renew or rotate
/// the run lease, allowing coordinator heartbeats to remain authoritative.
pub struct OrmAiLiveDeltaService {
    pub(super) run_service: OrmAiRunService,
    runtime: Arc<AiRuntime>,
    clock: Arc<dyn Clock>,
    pub(super) limits: AiLiveDeltaPersistenceLimits,
}

impl OrmAiLiveDeltaService {
    /// Creates a protected durable provisional-event sink.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        clock: Arc<dyn Clock>,
        limits: AiLiveDeltaPersistenceLimits,
    ) -> Self {
        Self {
            run_service,
            runtime,
            clock,
            limits,
        }
    }

    pub(super) async fn current_policy(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(ResolvedPrincipal, AiContentProtectionPolicy), AiError> {
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), lease) {
            return Err(AiError::RuntimeNotReady);
        }
        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        let now = self.clock.now();
        if principal.reference() != lease.principal_reference()
            || principal.resolved_at() > now
            || now - principal.resolved_at() >= self.limits.maximum_principal_age()
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .runtime
            .access_policy()
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .runtime
                .access_policy()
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
            .runtime
            .content_protection_policy_resolver()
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
            .runtime
            .content_protector()
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}
