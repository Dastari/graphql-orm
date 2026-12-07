use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agql_auth::Clock;
use graphql_orm::db::Database;
use uuid::Uuid;

use super::claiming::WaiterFailureState;
use super::types::AiSubscriptionWaitLimits;
use crate::{
    AiEgressDecisionAudit, AiOrmBackend, AiReplayableSubscriptionSourceRegistry,
    AiRulePolicyService, OrmAiRunService,
};

/// Generated-ORM durable subscription-wait service.
///
/// Registration captures replay position before atomically ending the active
/// run attempt. The run keeps no worker/provider/coordinator lease while the
/// separately fenced waiter worker is active.
pub struct OrmAiSubscriptionWaitService {
    pub(super) run_service: OrmAiRunService,
    pub(super) runtime: Arc<crate::AiRuntime>,
    pub(super) sources: Arc<AiReplayableSubscriptionSourceRegistry>,
    pub(super) rule_service: Arc<dyn AiRulePolicyService>,
    pub(super) egress_audit: Arc<dyn AiEgressDecisionAudit>,
    pub(super) provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiSubscriptionWaitLimits,
    pub(super) failure_episode_state: Mutex<BTreeMap<Uuid, WaiterFailureState>>,
}

impl OrmAiSubscriptionWaitService {
    /// Creates a durable wait service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<crate::AiRuntime>,
        sources: Arc<AiReplayableSubscriptionSourceRegistry>,
        rule_service: Arc<dyn AiRulePolicyService>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiSubscriptionWaitLimits,
    ) -> Self {
        Self {
            run_service,
            runtime,
            sources,
            rule_service,
            egress_audit,
            provider_session_service: None,
            clock,
            limits,
            failure_episode_state: Mutex::new(BTreeMap::new()),
        }
    }

    /// Enables exact parking and resumption for provider-retained turns.
    ///
    /// Stateless continuations do not use this service. A retained provider
    /// result is rejected unless this service is configured, so a durable wait
    /// can never release a live provider-session claim into an ordinary active
    /// state.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    /// Returns the underlying generated-ORM database.
    pub fn database(&self) -> &Database<AiOrmBackend> {
        self.run_service.database()
    }

    /// The crate's internal handle: the host handle behind the custody field policy.
    pub(crate) fn custody_database(&self) -> &Database<AiOrmBackend> {
        self.run_service.custody_database()
    }
}
