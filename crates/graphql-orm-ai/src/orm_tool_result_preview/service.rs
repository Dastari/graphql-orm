//! Service type, configuration, content unsealing, and trait entrypoint for tool result previews.

use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;

use crate::AiOrmBackend;
use crate::orm_sessions::map_protection;
use crate::{
    AiError, AiToolCallResultPreviewInput, AiToolCallResultPreviewService,
    AiToolCallResultPreviewView, AiToolResultPreviewAuthorizer, ContentProtectionContext,
    ProtectedContentEnvelope,
};

const MAXIMUM_BROWSER_ARGUMENT_BYTES: usize = 64 * 1024;

/// Generated-ORM result-preview service for application hosts.
///
/// Request methods refuse a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`] before any read or write: resolving
/// such a credential would yield the full user behind it.
pub struct OrmAiToolCallResultPreviewService {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) runtime: Arc<crate::AiRuntime>,
    pub(super) authorizer: Arc<dyn AiToolResultPreviewAuthorizer>,
    pub(super) principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiToolCallResultPreviewService {
    /// Creates a default-deny preview service around one closed runtime and
    /// mandatory host row/field authorization seam.
    pub fn new(
        database: Database<AiOrmBackend>,
        runtime: Arc<crate::AiRuntime>,
        authorizer: Arc<dyn AiToolResultPreviewAuthorizer>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            runtime,
            authorizer,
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

    pub(super) async fn open(
        &self,
        policy: &crate::AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.runtime
            .content_protector()
            .open(policy, &context, &envelope)
            .await
            .map_err(map_protection)
    }

    pub(super) async fn project_arguments(
        &self,
        principal: &agql_auth::ResolvedPrincipal,
        scope: &crate::AiScope,
        descriptor: &crate::AiToolDescriptor,
        arguments: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, AiError> {
        let Some(projected) = self
            .authorizer
            .authorize_and_project_arguments(principal, scope, descriptor, arguments)
            .await?
        else {
            return Ok(None);
        };
        if serde_json::to_vec(&projected)
            .map_err(|_| AiError::PersistenceFailed)?
            .len()
            > MAXIMUM_BROWSER_ARGUMENT_BYTES
        {
            return Err(AiError::Forbidden);
        }
        Ok(Some(projected))
    }
}

#[async_trait]
impl AiToolCallResultPreviewService for OrmAiToolCallResultPreviewService {
    async fn result_preview(
        &self,
        principal: &AuthPrincipal,
        input: AiToolCallResultPreviewInput,
    ) -> Result<Option<AiToolCallResultPreviewView>, AiError> {
        let Some(admitted) = self.admit_preview(principal, input).await? else {
            return Ok(None);
        };
        self.build_preview(admitted).await
    }
}
