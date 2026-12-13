use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, RecentMfaPolicy};
use graphql_orm::db::Database;

use crate::{
    AiApprovalAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiOrmBackend,
    AiToolCatalog, OrmAiRunService,
};

use super::limits::AiApprovalServiceLimits;
#[cfg(doc)]
use crate::AiError;

/// Protected approval lifecycle using generated ORM APIs only.
///
/// Request methods refuse a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`] before any read or write: resolving
/// such a credential would yield the full user behind it.
#[derive(Clone)]
pub struct OrmAiApprovalService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    pub(super) host_database: Database<AiOrmBackend>,
    pub(super) run_service: OrmAiRunService,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiApprovalAccessPolicy>,
    pub(super) tool_catalog: Arc<AiToolCatalog>,
    pub(super) recent_mfa_policy: RecentMfaPolicy,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiApprovalServiceLimits,
    pub(super) principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiApprovalService {
    /// Creates a fail-closed approval lifecycle.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiApprovalAccessPolicy>,
        tool_catalog: Arc<AiToolCatalog>,
        recent_mfa_policy: RecentMfaPolicy,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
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
            tool_catalog,
            recent_mfa_policy,
            protection_policy,
            content_protector,
            clock,
            limits: AiApprovalServiceLimits::default(),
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
    pub fn with_limits(mut self, limits: AiApprovalServiceLimits) -> Self {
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
}
