use std::sync::Arc;

use agql_auth::{
    AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use time::{Duration, OffsetDateTime};

use super::limits::AiSessionTitleWorkLimits;
use super::records::validate_active_claim_record;
use crate::AiOrmBackend;
use crate::orm_sessions::map_protection;
use crate::orm_support::{map_orm, principal_identity, record_scope};
use crate::persistence::{AiSessionRecord, AiSessionTitleWorkRecord};
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiError, AiSessionAction, AiSessionId, AiSessionTitleCommitOutcome,
    AiSessionTitleWorkClaim, AiSessionTitleWorkInput, AiSessionTitleWorkService,
    ContentProtectionContext, ProtectedContentEnvelope,
};

/// Generated-ORM-only title-work scheduler and conditional commit service.
///
/// The service has no provider dependency. It opens the protected first user
/// message only after exact current-principal and owner/scope authorization,
/// and it repeats that boundary before committing a generated title.
pub struct OrmAiSessionTitleWorkService {
    pub(super) database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiSessionTitleWorkLimits,
}

impl OrmAiSessionTitleWorkService {
    /// Creates a provider-neutral durable title-work service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        clock: Arc<dyn Clock>,
        limits: AiSessionTitleWorkLimits,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            access_policy,
            protection_policy,
            content_protector,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            clock,
            limits,
        }
    }

    pub(super) async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if resolved.reference() != reference
            || resolved.resolved_at() > now
            || now - resolved.resolved_at() >= self.limits.maximum_principal_age
            || reference
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    pub(super) async fn load_owned_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<AiSessionRecord, AiError> {
        let session = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (kind, subject) = principal_identity(principal);
        if session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.deleted_at.is_some()
        {
            return Err(AiError::NotFound);
        }
        if !self
            .access_policy
            .can_access_session(principal, session_id, action)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_scope(principal, &record_scope(&session), action)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(session)
    }

    pub(super) async fn current_claim_record(
        &self,
        claim: &AiSessionTitleWorkClaim,
        now: OffsetDateTime,
    ) -> Result<AiSessionTitleWorkRecord, AiError> {
        let record = AiSessionTitleWorkRecord::find_by_id(&self.database, &claim.work_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        validate_active_claim_record(&record, claim, now).map_err(map_orm)?;
        Ok(record)
    }

    pub(super) async fn protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &crate::AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self.protection_policy.resolve(principal, scope).await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    pub(super) async fn protect_value(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(policy, &context, value)
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    pub(super) async fn open_value(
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
            .map_err(map_protection)
    }
}

#[async_trait]
impl AiSessionTitleWorkService for OrmAiSessionTitleWorkService {
    async fn claim_next(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiSessionTitleWorkClaim>, AiError> {
        self.claim_next_impl(worker_id).await
    }

    async fn open_first_message(
        &self,
        claim: &AiSessionTitleWorkClaim,
    ) -> Result<AiSessionTitleWorkInput, AiError> {
        self.open_first_message_impl(claim).await
    }

    async fn heartbeat(
        &self,
        claim: &AiSessionTitleWorkClaim,
    ) -> Result<AiSessionTitleWorkClaim, AiError> {
        self.heartbeat_impl(claim).await
    }

    async fn complete(
        &self,
        claim: &AiSessionTitleWorkClaim,
        title: String,
    ) -> Result<AiSessionTitleCommitOutcome, AiError> {
        self.complete_impl(claim, title).await
    }

    async fn schedule_retry(
        &self,
        claim: &AiSessionTitleWorkClaim,
        delay: Duration,
        error_code: String,
    ) -> Result<(), AiError> {
        self.schedule_retry_impl(claim, delay, error_code).await
    }

    async fn fail(
        &self,
        claim: &AiSessionTitleWorkClaim,
        error_code: String,
    ) -> Result<(), AiError> {
        self.update_terminal_failure(claim, error_code).await
    }
}
