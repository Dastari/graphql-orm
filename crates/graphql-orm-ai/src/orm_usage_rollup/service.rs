use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use super::limits::AiUsageRollupLimits;
use super::validation::validate_scope;
use crate::AiOrmBackend;
use crate::{
    AiError, AiScope, AiUsageAccessPolicy, AiUsageDetailConnection, AiUsageDetailFilter,
    AiUsageReadAccess, AiUsageRollupQuery, AiUsageRollupService, AiUsageRollupView,
};

/// ORM-backed authenticated usage rollup and 5-channel detail service.
///
/// Enforces [`AiUsageAccessPolicy`] (`Denied`, `OwnPrincipal`, `WholeScope`)
/// and exact tenant boundaries on every request. Under
/// [`AiUsageReadAccess::OwnPrincipal`], queries are restricted to the caller's
/// own rows and `principal_kind`/`principal_subject` are redacted/omitted from
/// every returned rollup bucket.
///
/// Corrupt persisted rows (such as negative token counters or sub-channels
/// exceeding totals) fail closed with [`AiError::InvalidConfiguration`].
#[derive(Clone)]
pub struct OrmAiUsageRollupService {
    pub(super) database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiUsageAccessPolicy>,
    pub(super) limits: AiUsageRollupLimits,
}

impl OrmAiUsageRollupService {
    /// Creates a bounded usage rollup and detail service over the AI ORM database.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiUsageAccessPolicy>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            access_policy,
            limits: AiUsageRollupLimits::default(),
        }
    }

    /// Overrides the default scan bounds for rollup queries.
    #[must_use]
    pub const fn with_limits(mut self, limits: AiUsageRollupLimits) -> Self {
        self.limits = limits;
        self
    }

    pub(super) async fn authorize(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiUsageReadAccess, AiError> {
        validate_scope(scope)?;
        if let Some(tenant_id) = principal.tenant_id()
            && scope.tenant_id.as_deref() != Some(tenant_id)
        {
            return Err(AiError::Forbidden);
        }
        let access = self.access_policy.read_access(principal, scope).await;
        if access == AiUsageReadAccess::Denied {
            return Err(AiError::Forbidden);
        }
        Ok(access)
    }
}

#[async_trait]
impl AiUsageRollupService for OrmAiUsageRollupService {
    async fn usage_rollup(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        query: AiUsageRollupQuery,
    ) -> Result<AiUsageRollupView, AiError> {
        self.execute_usage_rollup(principal, scope, query).await
    }

    async fn usage_details(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        filter: AiUsageDetailFilter,
        page: ValidatedKeysetConnection,
    ) -> Result<AiUsageDetailConnection, AiError> {
        self.execute_usage_details(principal, scope, filter, page)
            .await
    }
}
