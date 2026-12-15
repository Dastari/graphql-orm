//! Current principal, session, rule and protection checks of durable waits.

use agql_auth::{PrincipalReference, ResolvedPrincipal};
use serde_json::Value;

use crate::content_protection::{map_stored_protection_error, stored_envelope};
use crate::orm_sessions::map_protection;
use crate::orm_support::{principal_identity, record_scope};
use crate::persistence::{AiSessionRecord, AiSubscriptionWaiterRecord};
use crate::{
    AiAgentRuleResolution, AiContentProtectionPolicy, AiError, AiRuleRunUsage, AiRunLease, AiScope,
    AiSessionAction, AiSessionId, ContentProtectionContext, ToolMaturity, ai_scope_key,
};

use super::service::OrmAiSubscriptionWaitService;

impl OrmAiSubscriptionWaitService {
    pub(super) fn ensure_fresh(
        &self,
        resolved: &ResolvedPrincipal,
        expected: &PrincipalReference,
    ) -> Result<(), AiError> {
        let now = self.clock.now();
        if resolved.reference() != expected
            || resolved.resolved_at() > now
            || now - resolved.resolved_at() >= self.limits.maximum_principal_age
            || expected
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }

    pub(super) async fn authorize_session(
        &self,
        principal: &ResolvedPrincipal,
        session: &AiSessionRecord,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(), AiError> {
        let (kind, subject) = principal_identity(principal.principal());
        if session.id != lease.session_id().0
            || session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.state != "active"
            || session.deleted_at.is_some()
            || record_scope(session) != *scope
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    AiSessionId(session.id),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(super) async fn authorize_waiter_session(
        &self,
        principal: &ResolvedPrincipal,
        session: &AiSessionRecord,
        waiter: &AiSubscriptionWaiterRecord,
        scope: &AiScope,
    ) -> Result<(), AiError> {
        let (kind, subject) = principal_identity(principal.principal());
        if session.id != waiter.session_id
            || waiter.run_id.is_nil()
            || waiter.owner_principal_kind != kind
            || waiter.owner_subject != subject
            || session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.state != "active"
            || session.deleted_at.is_some()
            || record_scope(session) != *scope
            || waiter.scope_key != ai_scope_key(scope)
            || waiter.scope_kind != scope.kind
            || waiter.scope_id != scope.id
            || waiter.tenant_id != scope.tenant_id
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    AiSessionId(session.id),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(super) async fn current_protection_policy(
        &self,
        principal: &ResolvedPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), scope)
            .await?;
        if policy.scope != *scope {
            return Err(AiError::Forbidden);
        }
        if !policy.ready {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    /// Resolves current rules and proves they are the wait's rules and admit
    /// its subscription as an approval-free read.
    ///
    /// The subscription is classified by its **capability** fingerprint:
    /// the fingerprint of the definition a direct call was offered, and of
    /// the resolved subscription a broker call named, never the broker
    /// definition's. A rule allowlist therefore admits a subscription by
    /// the same fingerprint for both routes.
    pub(super) async fn authorize_rules(
        &self,
        principal: &ResolvedPrincipal,
        scope: &AiScope,
        expected_fingerprint: &str,
        usage: AiRuleRunUsage,
        capability_fingerprint: &str,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let rules = self
            .rule_service
            .resolve_for_run(principal.principal(), scope.clone())
            .await?;
        if rules.target_scope() != scope
            || rules.fingerprint() != expected_fingerprint
            || rules.constrain_tool(
                capability_fingerprint,
                ToolMaturity::ReadOnly,
                crate::AiApprovalRule::None,
            ) != Some(crate::AiApprovalRule::None)
        {
            return Err(AiError::Forbidden);
        }
        let resolution = AiAgentRuleResolution::new(rules, self.clock.now())?;
        usage.validate(&resolution)?;
        Ok(resolution)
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
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    /// Opens stored content of a wait. [`AiError::Conflict`] means that the
    /// content itself is damaged, which no later attempt can change.
    pub(super) async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &Value,
    ) -> Result<Value, AiError> {
        let envelope = stored_envelope(value)?;
        self.runtime
            .content_protector()
            .open(policy, &context, &envelope)
            .await
            .map_err(|error| map_stored_protection_error("subscription_wait", error))
    }
}
