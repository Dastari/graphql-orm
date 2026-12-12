//! The durable subscription-wait service handle and its construction.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agql_auth::Clock;
use graphql_orm::db::Database;
use uuid::Uuid;

use crate::{
    AiEgressDecisionAudit, AiOrmBackend, AiReplayableSubscriptionSourceRegistry,
    AiRulePolicyService, OrmAiRunService,
};

use super::claiming::WaiterFailureState;
use super::types::AiSubscriptionWaitLimits;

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
    pub(super) capability_broker: Option<Arc<crate::AiCapabilityDiscoveryBroker>>,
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
            capability_broker: None,
            clock,
            limits,
            failure_episode_state: Mutex::new(BTreeMap::new()),
        }
    }

    /// Enables durable waits registered through the fixed capability broker.
    ///
    /// Pass the host's [`crate::AiCapabilityDiscoveryBroker`]: the one whose
    /// current index and host capability policy decide brokered capabilities.
    /// A broker-routed wait is re-admitted by this broker at registration and
    /// again at every claim, delivery and resumption, for the run that
    /// registered it
    /// ([`crate::AiCapabilityDiscoveryBroker`]'s current index must still
    /// hold the exact subscription entry, and its host policy must still
    /// admit it). A removed or replaced entry closes the wait as
    /// `capability_stale`; a policy denial closes it as
    /// `subscription_authority_revoked`. Without this, every broker-routed
    /// registration is refused and every existing broker-routed wait closes
    /// at its next claim. Direct waits do not use it.
    #[must_use]
    pub fn with_capability_broker(
        mut self,
        broker: Arc<crate::AiCapabilityDiscoveryBroker>,
    ) -> Self {
        self.capability_broker = Some(Arc::new(self.runtime.bind_capability_broker(&broker)));
        self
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
