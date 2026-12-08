use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm_storage::BlobStore;
use uuid::Uuid;

use super::limits::{AiAttachmentCleanupLimits, AiAttachmentServiceLimits};
use super::support::{is_session_owner, map_protection, session_scope};
use crate::AiOrmBackend;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiAttachmentAcceptancePolicy, AiAttachmentScanner, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtector, AiError, AiProviderFileDeletionService,
    AiScope, AiSessionAction, AiSessionId, ContentProtectionContext,
};

/// ORM-backed attachment service using a provider-neutral blob store.
///
/// Raw object keys never leave this service. Every phase verifies the current
/// authenticated owner and ordinary session/scope policy. External bytes move
/// from a random scope-bound quarantine key to a random final key only after
/// an exact full-object scan and a separate host acceptance decision.
///
/// Listing, upload tickets, byte upload, finalization and removal refuse a
/// sessionless or session-bound delegated credential, and one with no grant
/// kind that carries an actor or exact operation binding, with
/// [`AiError::ReauthorizationFailed`] before any read or write, as the session
/// roots do. Provider resolution for a lease is unchanged.
pub struct OrmAiAttachmentService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    pub(super) blob_store: Arc<dyn BlobStore>,
    pub(super) scanner: Arc<dyn AiAttachmentScanner>,
    pub(super) acceptance_policy: Arc<dyn AiAttachmentAcceptancePolicy>,
    pub(super) provider_file_deletion: Option<Arc<dyn AiProviderFileDeletionService>>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiAttachmentServiceLimits,
    pub(super) cleanup_limits: AiAttachmentCleanupLimits,
}

impl OrmAiAttachmentService {
    /// Creates an attachment service with secure default hard limits.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        blob_store: Arc<dyn BlobStore>,
        scanner: Arc<dyn AiAttachmentScanner>,
        acceptance_policy: Arc<dyn AiAttachmentAcceptancePolicy>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            access_policy,
            protection_policy,
            content_protector,
            blob_store,
            scanner,
            acceptance_policy,
            provider_file_deletion: None,
            clock,
            limits: AiAttachmentServiceLimits::default(),
            cleanup_limits: AiAttachmentCleanupLimits::default(),
        }
    }

    /// Overrides deployment hard limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiAttachmentServiceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Overrides bounded cleanup worker limits.
    #[must_use]
    pub fn with_cleanup_limits(mut self, limits: AiAttachmentCleanupLimits) -> Self {
        self.cleanup_limits = limits;
        self
    }

    /// Installs the trusted exact-reference provider-file deletion boundary.
    ///
    /// Without this boundary, artifacts carrying provider references remain
    /// fail-closed under bounded retry. Installing it grants authority only for
    /// references selected by a fenced deleting-session artifact claim.
    #[must_use]
    pub fn with_provider_file_deletion_service(
        mut self,
        service: Arc<dyn AiProviderFileDeletionService>,
    ) -> Self {
        self.provider_file_deletion = Some(service);
        self
    }

    /// Returns the ORM database handle for host composition.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub const fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    pub(super) async fn visible_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<AiSessionRecord, AiError> {
        if !self
            .access_policy
            .can_access_session(principal, session_id, action)
            .await
            .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let session = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if !is_session_owner(principal, &session) || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = session_scope(&session);
        if !self
            .access_policy
            .can_access_scope(principal, &scope, action)
            .await
            .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(session)
    }

    async fn protection_policy(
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
        principal: &AuthPrincipal,
        scope: &AiScope,
        event_id: Uuid,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let policy = self.protection_policy(principal, scope).await?;
        let context = ContentProtectionContext {
            entity: "graphql_orm_ai_session_events".to_owned(),
            row_id: event_id.to_string(),
            field: "protected_payload".to_owned(),
            scope: scope.clone(),
        };
        let envelope = self
            .content_protector
            .protect(&policy, &context, value)
            .await
            .map_err(map_protection)?;
        let current = self.protection_policy(principal, scope).await?;
        if current != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}
