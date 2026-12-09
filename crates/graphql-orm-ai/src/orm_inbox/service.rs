//! Current-principal durable inbox service definition and builder methods.

use std::sync::Arc;
use std::time::Duration;

use agql_auth::CurrentPrincipalResolver;
use graphql_orm::db::Database;

#[cfg(doc)]
use crate::AiError;
use crate::{AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiOrmBackend};

/// Current-principal durable inbox service.
///
/// Opening a stream refuses a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`]: the stream refreshes its principal
/// through the resolver, which would yield the full user behind it. The page
/// refuses the same credentials before any read, so both agree.
pub struct OrmAiInboxService {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) reauthorization_interval: Duration,
    pub(super) replay_page_size: i64,
    pub(super) principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiInboxService {
    /// Creates a service with 30-second reauthorization and 100-event replay
    /// pages.
    pub fn new(
        database: Database<AiOrmBackend>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            principal_resolver: principal_resolver.into(),
            access_policy,
            protection_policy,
            content_protector,
            reauthorization_interval: Duration::from_secs(30),
            replay_page_size: 100,
            principal_projection: None,
        }
    }

    /// Stamps the host's verified namespace into the reference an inbox
    /// stream resolves. The projected reference is strictly resolved before
    /// the first page. Must match the session service's projection. Without
    /// it, streams use `principal.reference()` and the caller as before.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Overrides the periodic principal/session/scope reauthorization
    /// interval. Zero is rejected when a stream opens.
    #[must_use]
    pub fn with_reauthorization_interval(mut self, interval: Duration) -> Self {
        self.reauthorization_interval = interval;
        self
    }

    /// Overrides durable replay page size, validated within `1..=500` when a
    /// stream opens.
    #[must_use]
    pub fn with_replay_page_size(mut self, page_size: i64) -> Self {
        self.replay_page_size = page_size;
        self
    }

    pub(super) fn clone_for_stream(&self) -> Self {
        Self {
            database: self.database.clone(),
            principal_resolver: self.principal_resolver.clone(),
            access_policy: self.access_policy.clone(),
            protection_policy: self.protection_policy.clone(),
            content_protector: self.content_protector.clone(),
            reauthorization_interval: self.reauthorization_interval,
            replay_page_size: self.replay_page_size,
            principal_projection: self.principal_projection.clone(),
        }
    }
}
