use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver};
use graphql_orm::db::Database;

use super::super::types::{AiApprovalWaitReconciliationLimits, AiApprovalWaitReconciliationPolicy};
use crate::{AiContentProtectionPolicyResolver, AiContentProtector, AiOrmBackend, OrmAiRunService};

/// ORM-backed bounded reconciler for live runs parked on approval.
///
/// The worker rehydrates the current principal and current deployment wait
/// policy before retaining a pending or approved wait. It can only leave the
/// wait parked, cancel it, or close malformed linkage as `RecoveryRequired`.
/// It never claims, consumes, resumes, or executes an approval.
#[derive(Clone)]
pub struct OrmAiApprovalWaitReconciliationService {
    pub(in crate::orm_approvals) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    pub(in crate::orm_approvals) host_database: Database<AiOrmBackend>,
    pub(super) run_service: OrmAiRunService,
    pub(in crate::orm_approvals) principal_resolver:
        crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) wait_policy: Arc<dyn AiApprovalWaitReconciliationPolicy>,
    pub(in crate::orm_approvals) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) clock: Arc<dyn Clock>,
    pub(in crate::orm_approvals) limits: AiApprovalWaitReconciliationLimits,
    pub(in crate::orm_approvals) scan_cursor: Arc<std::sync::Mutex<Option<String>>>,
}

impl OrmAiApprovalWaitReconciliationService {
    /// Creates a fail-closed live approval-wait reconciler.
    pub fn new(
        database: Database<AiOrmBackend>,
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        wait_policy: Arc<dyn AiApprovalWaitReconciliationPolicy>,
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
            wait_policy,
            protection_policy,
            content_protector,
            clock,
            limits: AiApprovalWaitReconciliationLimits::default(),
            scan_cursor: Arc::default(),
        }
    }

    /// Overrides deployment-owned hard limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiApprovalWaitReconciliationLimits) -> Self {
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
