//! `OrmAiProviderSessionService` type definition, constructor, and host database accessor.

use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver};
use graphql_orm::db::Database;
use time::Duration;

use crate::AiOrmBackend;
use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiError,
    AiProviderSessionLimits,
};

/// Generated-ORM provider-session store with protected cursors and exact
/// run/session fencing.
pub struct OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(in crate::orm_provider_session) content_protector: Arc<dyn AiContentProtector>,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(in crate::orm_provider_session) clock: Arc<dyn Clock>,
    pub(in crate::orm_provider_session) limits: AiProviderSessionLimits,
    pub(super) maximum_principal_age: Duration,
    /// Process-local resume offset for the parked-wait fallback page.
    /// Cleanup reaches a park behind a full window of parks that it cannot
    /// read only by going on from here, so the service must be reused.
    pub(in crate::orm_provider_session) parked_scan_offset: Arc<std::sync::Mutex<usize>>,
}

impl OrmAiProviderSessionService {
    /// Creates a protected provider-session lifecycle.
    ///
    /// `maximum_principal_age` applies at every owner-authorized binding,
    /// claim, open, heartbeat, and commit boundary.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the freshness
    /// bound is positive and at most one hour.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        clock: Arc<dyn Clock>,
        limits: AiProviderSessionLimits,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        if !maximum_principal_age.is_positive() || maximum_principal_age > Duration::hours(1) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-session principal freshness".to_owned(),
            ));
        }
        Ok(Self {
            host_database,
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
            maximum_principal_age,
            parked_scan_offset: Arc::default(),
        })
    }

    /// Returns the underlying database for host-scheduled composition.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub const fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }
}
