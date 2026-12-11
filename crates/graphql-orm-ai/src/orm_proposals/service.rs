use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_support::{content_context, map_orm, record_scope};
use crate::persistence::{AiProposalRecord, AiSessionRecord};
use crate::{
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiError,
    AiProposalAccessPolicy, AiProposalAction, AiProposalCatalog, AiProposalView, AiScope,
    AiSessionId, ContentProtectionContext, OrmAiRunService, ProtectedContentEnvelope,
};

use super::types::AiProposalServiceLimits;
use super::validation::{canonical_second, map_protection};

/// Protected proposal staging service using generated ORM APIs only.
///
/// Request methods refuse a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`] before any read or write: resolving
/// such a credential would yield the full user behind it.
#[derive(Clone)]
pub struct OrmAiProposalService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    pub(super) host_database: Database<AiOrmBackend>,
    pub(super) run_service: OrmAiRunService,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiProposalAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) catalog: Arc<AiProposalCatalog>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiProposalServiceLimits,
    pub(super) principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiProposalService {
    /// Creates a protected proposal service.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiProposalAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        catalog: Arc<AiProposalCatalog>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            access_policy,
            protection_policy,
            content_protector,
            catalog,
            clock,
            limits: AiProposalServiceLimits::default(),
            principal_projection: None,
        }
    }

    /// Stamps the host's verified namespace into the reference this service
    /// resolves for each caller. Must match the projection installed on the
    /// session service. Without it the reference is `principal.reference()`.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Overrides deployment-owned hard limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiProposalServiceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the ORM database handle for host schema wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    pub(super) async fn resolve_current(
        &self,
        reference: &PrincipalReference,
        now: OffsetDateTime,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        if resolved.resolved_at() > now
            || now - resolved.resolved_at() > self.limits.maximum_principal_age
            || resolved.reference() != reference
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    pub(super) async fn current_request_principal(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<AuthPrincipal, AiError> {
        Ok(self
            .resolve_current(
                &crate::principal_projection::request_admission_reference(
                    self.principal_projection.as_deref(),
                    principal,
                )?,
                canonical_second(self.clock.now()),
            )
            .await?
            .into_principal())
    }

    pub(super) async fn protection_policy(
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

    pub(super) async fn visible_context(
        &self,
        principal: &AuthPrincipal,
        proposal: &AiProposalRecord,
        action: AiProposalAction,
    ) -> Result<(AiScope, AiContentProtectionPolicy), AiError> {
        let session = AiSessionRecord::find_by_id(&self.database, &proposal.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting"
            || session.deleted_at.is_some()
            || session.scope_kind != proposal.scope_kind
            || session.scope_id != proposal.scope_id
        {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !crate::orm_approvals::principal_tenant_permits(principal, &scope)
            || !self
                .access_policy
                .can_access_proposal(principal, &scope, AiSessionId(session.id), action)
                .await
        {
            return Err(AiError::NotFound);
        }
        let policy = self.protection_policy(principal, &scope).await?;
        Ok((scope, policy))
    }

    pub(super) async fn view(
        &self,
        principal: &AuthPrincipal,
        record: &AiProposalRecord,
    ) -> Result<AiProposalView, AiError> {
        let (scope, policy) = self
            .visible_context(principal, record, AiProposalAction::Read)
            .await?;
        let payload = self
            .open_value(
                &policy,
                content_context(
                    "graphql_orm_ai_proposals",
                    record.id,
                    "protected_payload",
                    &scope,
                ),
                record
                    .protected_payload
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let sources = record
            .source_references
            .clone()
            .ok_or(AiError::PersistenceFailed)?;
        let state = if record.state == "pending_review"
            && record
                .expires_at
                .is_some_and(|expiry| expiry <= self.clock.now().unix_timestamp())
        {
            "expired".to_owned()
        } else {
            record.state.clone()
        };
        Ok(AiProposalView {
            id: record.id,
            session_id: record.session_id,
            run_id: record.run_id,
            scope_kind: record.scope_kind.clone(),
            scope_id: record.scope_id.clone(),
            proposal_type: record.proposal_type.clone(),
            schema_version: record.schema_version.clone(),
            payload: async_graphql::Json(payload),
            sources: async_graphql::Json(sources),
            item_count: record.item_count,
            state,
            created_by_subject: record.created_by_subject.clone(),
            reviewed_by_subject: record.reviewed_by_subject.clone(),
            applied_resource_ref: record.applied_resource_ref.clone(),
            application_audit_ref: record.application_audit_ref.clone(),
            created_at: record.created_at,
            reviewed_at: record.reviewed_at,
            expires_at: record.expires_at,
            row_version: record.row_version,
        })
    }
}
