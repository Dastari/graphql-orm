use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver};

use super::types::AiContextCompactionLimits;
use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector, OrmAiRunService,
};

/// ORM-backed context compaction and latest-checkpoint service.
///
/// Preparation and loading rehydrate the current principal and renew the run
/// fence. Persistence accepts only a result produced from the exact prepared
/// request with a committed budget observation and exact source manifest, then
/// rechecks every source row and block atomically before inserting the
/// protected summary.
pub struct OrmAiContextCompactionService {
    pub(super) run_service: OrmAiRunService,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiContextCompactionLimits,
}

impl OrmAiContextCompactionService {
    /// Creates a protected context-compaction service.
    pub fn new(
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        clock: Arc<dyn Clock>,
        limits: AiContextCompactionLimits,
    ) -> Self {
        Self {
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            access_policy,
            protection_policy,
            content_protector,
            clock,
            limits,
        }
    }
}
