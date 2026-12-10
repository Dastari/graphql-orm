//! `OrmAiSessionService` type definition, constructor, and internal accessors.

use std::sync::Arc;

use graphql_orm::db::Database;

use super::super::types::AiSessionServiceLimits;
#[cfg(doc)]
use crate::AiError;
use crate::AiOrmBackend;
use crate::{AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector};

/// Concrete owner-isolated session service using generated ORM repository and
/// transaction APIs only. It never executes backend-specific SQL.
///
/// Every root, including message submission, refuses a sessionless or
/// session-bound delegated credential, and one with no grant kind that carries
/// an actor or exact operation binding, with [`AiError::ReauthorizationFailed`]
/// before any policy call, read or write. Submission persists the caller's
/// reference as the new run's principal, and workers resolve it to the user
/// behind it, so such a credential would otherwise queue a run acting with the
/// full user's authority. The refusal applies whether or not run authorization
/// or submission admission is installed; neither admits these credentials.
pub struct OrmAiSessionService {
    pub(in crate::orm_sessions) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    pub(in crate::orm_sessions) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(in crate::orm_sessions) limits: AiSessionServiceLimits,
    pub(in crate::orm_sessions) run_authorization: Option<Arc<crate::AiRunAuthorization>>,
    pub(in crate::orm_sessions) execution_selection_resolver:
        Option<Arc<dyn crate::AiSessionExecutionSelectionResolver>>,
    pub(in crate::orm_sessions) principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
    pub(in crate::orm_sessions) submission_admission:
        Option<crate::principal_projection::AiSubmissionAdmission>,
    pub(in crate::orm_sessions) entity_references: Option<crate::AiEntityReferenceRegistry>,
    pub(super) clock: Arc<dyn agql_auth::Clock>,
}

impl OrmAiSessionService {
    /// Creates a durable session service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            access_policy,
            protection_policy,
            content_protector,
            limits: AiSessionServiceLimits::default(),
            run_authorization: None,
            execution_selection_resolver: None,
            principal_projection: None,
            submission_admission: None,
            entity_references: None,
            clock: Arc::new(agql_auth::SystemClock),
        }
    }

    pub(in crate::orm_sessions) fn now_unix_seconds(&self) -> i64 {
        self.clock.now().unix_timestamp()
    }

    pub(crate) fn principal_projection(&self) -> Option<&crate::AiPrincipalProjection> {
        self.principal_projection.as_deref()
    }

    /// Returns the underlying ORM database handle for schema composition and
    /// host wiring, without exposing a driver pool.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// The crate's internal handle: the host handle behind the custody field policy.
    pub(crate) fn custody_database(&self) -> &Database<AiOrmBackend> {
        &self.database
    }
}
