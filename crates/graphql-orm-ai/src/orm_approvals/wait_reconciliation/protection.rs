use agql_auth::{AuthPrincipal, PrincipalReference};
use uuid::Uuid;

use super::super::support::map_protection;
use super::OrmAiApprovalWaitReconciliationService;
use crate::orm_support::content_context;
use crate::{AiContentProtectionPolicy, AiError, AiScope};

impl OrmAiApprovalWaitReconciliationService {
    pub(super) async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let checked_at = self.clock.now();
        if resolved.resolved_at() > checked_at
            || checked_at - resolved.resolved_at() > self.limits.maximum_principal_age
            || resolved.reference() != reference
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    pub(super) async fn current_protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self.protection_policy.resolve(principal, scope).await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    pub(super) async fn protect_event(
        &self,
        policy: &AiContentProtectionPolicy,
        event_id: Uuid,
        scope: &AiScope,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(
                policy,
                &content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    scope,
                ),
                value,
            )
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}
