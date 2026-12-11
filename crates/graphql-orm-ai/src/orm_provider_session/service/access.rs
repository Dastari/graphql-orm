//! Principal freshness, session authorization, protection-policy readiness, and active-context loading.

use agql_auth::{AuthPrincipal, PrincipalReference};
use graphql_orm::graphql::errors::OrmPublicError;

use super::OrmAiProviderSessionService;
use crate::orm_support::{map_orm, principal_identity, record_scope};
use crate::persistence::AiSessionRecord;
use crate::{
    AiContentProtectionPolicy, AiError, AiRunLease, AiScope, AiSessionAction, AiSessionId,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let current = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if current.reference() != reference
            || current.resolved_at() > now
            || now - current.resolved_at() >= self.maximum_principal_age
            || reference
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(current)
    }

    pub(in crate::orm_provider_session) async fn authorize_session(
        &self,
        principal: &AuthPrincipal,
        session: &AiSessionRecord,
    ) -> Result<AiScope, AiError> {
        let (kind, subject) = principal_identity(principal);
        if session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.state != "active"
            || session.deleted_at.is_some()
        {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(session);
        if !self
            .access_policy
            .can_access_session(principal, AiSessionId(session.id), AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_scope(principal, &scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(scope)
    }

    pub(in crate::orm_provider_session) async fn protection_policy(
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

    pub(in crate::orm_provider_session) async fn load_owned_active_context(
        &self,
        lease: &AiRunLease,
    ) -> Result<(agql_auth::ResolvedPrincipal, AiSessionRecord, AiScope), AiError> {
        let current = self.resolve_current(lease.principal_reference()).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let scope = self
            .authorize_session(current.principal(), &session)
            .await?;
        Ok((current, session, scope))
    }
}
