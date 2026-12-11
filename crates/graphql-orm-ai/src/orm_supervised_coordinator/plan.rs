//! Host-planned supervised provider turn contracts and planner trait.

use async_trait::async_trait;

use crate::{
    AiError, AiProviderCallPlan, AiResolvedRuleSet, AiRunLease, AiScope, AiToolResultEgressRoute,
};

/// One host-planned provider turn exposing immutable classified tools.
///
/// The ordinary constructor admits mutation bindings; the explicit native
/// constructor also admits read-only tools in the same retained turn.
/// Construction binds the exact resolved-rule scope, registered tool contracts,
/// provider-retained continuation, and a valid server-owned result route. It
/// grants no provider, budget, egress, approval, mutation, or resolver authority.
pub struct AiSupervisedAgentTurnPlan {
    pub(in crate::orm_supervised_coordinator) provider_call: AiProviderCallPlan,
    pub(in crate::orm_supervised_coordinator) provider_session:
        Option<crate::AiProviderSessionTurnPlan>,
    pub(in crate::orm_supervised_coordinator) result_egress_route: AiToolResultEgressRoute,
    pub(in crate::orm_supervised_coordinator) rules: AiResolvedRuleSet,
    pub(in crate::orm_supervised_coordinator) uses_byok: bool,
    pub(in crate::orm_supervised_coordinator) native: bool,
    pub(in crate::orm_supervised_coordinator) capability_delivery:
        Option<crate::AiCapabilityDeliveryTurn>,
}

impl AiSupervisedAgentTurnPlan {
    /// Creates an exact classified-mutation provider turn.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the provider plan contains
    /// only supervised one-shot tools, uses provider-retained continuation,
    /// matches the rule target, and the result route is valid.
    pub fn new(
        provider_call: AiProviderCallPlan,
        result_egress_route: AiToolResultEgressRoute,
        rules: AiResolvedRuleSet,
        uses_byok: bool,
    ) -> Result<Self, AiError> {
        if !provider_call.has_only_classified_mutations()
            || !provider_call.uses_provider_retained_continuation()
            || provider_call.scope() != rules.target_scope()
        {
            return Err(AiError::InvalidInput(
                "classified mutation turn is not exactly bound".to_owned(),
            ));
        }
        result_egress_route.validate()?;
        Ok(Self {
            provider_call,
            provider_session: None,
            result_egress_route,
            rules,
            uses_byok,
            native: false,
            capability_delivery: None,
        })
    }

    /// Creates an explicitly mixed native read/automatic/approval-required turn.
    ///
    /// A durable provider-session plan is mandatory. This does not relax read-only coordinators.
    ///
    /// # Errors
    /// Returns a conflict unless exact classified tools, scope, native shape and retained session match.
    pub fn new_classified_native(
        provider_call: AiProviderCallPlan,
        session: crate::AiProviderSessionTurnPlan,
        result_egress_route: AiToolResultEgressRoute,
        rules: AiResolvedRuleSet,
        uses_byok: bool,
    ) -> Result<Self, AiError> {
        if !provider_call.allows_native_control()
            || !provider_call.has_classified_application_tools()
            || !provider_call.uses_provider_retained_continuation()
            || provider_call.scope() != rules.target_scope()
            || !provider_call.matches_provider_session_descriptor(session.descriptor())
        {
            return Err(AiError::Conflict);
        }
        result_egress_route.validate()?;
        Ok(Self {
            provider_call,
            provider_session: Some(session),
            result_egress_route,
            rules,
            uses_byok,
            native: true,
            capability_delivery: None,
        })
    }

    /// Attaches one exact crate-owned capability delivery turn to native execution.
    ///
    /// Broker callbacks use the durable read-only broker. Static bootstrap mutations keep
    /// their classified path. When the session brokers generated mutations
    /// ([`crate::AiCapabilityBrokerSession::with_brokered_mutations`]), this turn's rules
    /// are bound to it: a mutation is discoverable only while they admit its exact
    /// fingerprint, and an execute that resolves to one is classified, rule-checked,
    /// approved and run as that mutation. The immutable retained-session fingerprint binds delivery
    /// mode, index, bootstrap tools, provider projection and model across approval waits.
    /// Loaded broker references remain fenced to their original run attempt.
    /// Client-deferred delivery is unavailable here because native callbacks cannot
    /// install definitions mid-turn; use the existing read-only coordinator for that mode.
    ///
    /// # Errors
    /// Rejects non-native/client-deferred turns, different offered definitions, or a different session binding.
    /// Returns [`AiError::Forbidden`] when the turn's hierarchical rules do not admit every
    /// brokered static tool as an approval-free read tool.
    pub fn with_capability_delivery(
        mut self,
        delivery: crate::AiCapabilityDeliveryTurn,
    ) -> Result<Self, AiError> {
        if !crate::orm_coordinator::brokered_static_tools_follow_rules(&delivery, &self.rules) {
            return Err(AiError::Forbidden);
        }
        if !self.native
            || delivery.mode() == crate::AiCapabilityDeliveryMode::ClientDeferred
            || !delivery.matches_offered_tools(self.provider_call.offered_tools())
            || self.provider_session.as_ref().is_none_or(|session| {
                session.descriptor().registration_fingerprint()
                    != delivery.session_binding().fingerprint()
            })
        {
            return Err(AiError::Conflict);
        }
        // Brokered mutations follow exactly this turn's rules, on this
        // turn's own delivery value only.
        let delivery = delivery.with_mutation_rules(&self.rules)?;
        self.capability_delivery = Some(delivery);
        Ok(self)
    }

    /// Binds this turn to one exact durable provider-session contract.
    ///
    /// # Errors
    ///
    /// Returns a conflict unless the provider/model/registration contract is
    /// exact for the already-validated provider call.
    pub fn with_provider_session(
        mut self,
        session: crate::AiProviderSessionTurnPlan,
    ) -> Result<Self, AiError> {
        if !self
            .provider_call
            .matches_provider_session_descriptor(session.descriptor())
            || self.capability_delivery.as_ref().is_some_and(|delivery| {
                session.descriptor().registration_fingerprint()
                    != delivery.session_binding().fingerprint()
            })
        {
            return Err(AiError::Conflict);
        }
        self.provider_session = Some(session);
        Ok(self)
    }

    #[cfg(test)]
    pub(super) fn test_with_provider_session(
        mut self,
        session: crate::AiProviderSessionTurnPlan,
    ) -> Self {
        self.provider_session = Some(session);
        self
    }

    pub(in crate::orm_supervised_coordinator) fn is_continuation(&self) -> bool {
        self.provider_call.is_continuation()
    }

    pub(in crate::orm_supervised_coordinator) fn into_parts(
        self,
    ) -> (
        AiProviderCallPlan,
        Option<crate::AiProviderSessionTurnPlan>,
        AiScope,
        String,
        AiToolResultEgressRoute,
        AiResolvedRuleSet,
        bool,
        Option<crate::AiCapabilityDeliveryTurn>,
    ) {
        let scope = self.provider_call.scope().clone();
        let correlation_id = self.provider_call.correlation_id().to_owned();
        (
            self.provider_call,
            self.provider_session,
            scope,
            correlation_id,
            self.result_egress_route,
            self.rules,
            self.uses_byok,
            self.capability_delivery,
        )
    }
}

pub(in crate::orm_supervised_coordinator) fn plan_binding(
    plan: &AiProviderCallPlan,
    result: &crate::AiProviderCallResult,
) -> Option<(crate::ToolMaturity, crate::AiApprovalRule)> {
    let call = result.tool_calls().first()?;
    plan.classified_mutation_binding(call.tool_fingerprint())
}

/// Host-owned construction of supervised initial and continuation turns.
///
/// Implementations select configuration, exact registered definitions,
/// provider/model, current rule evidence, atomic-budget estimate, and every
/// egress manifest. Ordinary continuation implementations use
/// [`AiProviderCallPlan::new_supervised_continuation_with_tools`]; explicit
/// classified-native implementations use
/// [`AiProviderCallPlan::new_continuation_with_classified_tools`].
#[async_trait]
pub trait AiSupervisedAgentTurnPlanner: Send + Sync {
    /// Builds the first turn for the selected supervised or classified-native mode.
    ///
    /// # Errors
    ///
    /// Returns a safe error when current configuration cannot produce an
    /// exact initial turn.
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError>;

    /// Builds the next turn from one opaque approved mutation result.
    ///
    /// # Errors
    ///
    /// Returns a safe error when the exact continuation cannot be bound to a
    /// fresh provider, budget, egress, route, and rule plan.
    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        continuation: crate::AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError>;

    /// Optionally reduces one SDK-proven unstarted image continuation after atomic quota denial.
    ///
    /// Default is no retry. The SDK releases its failed plan clones and refuses this callback
    /// if any other frozen plan survives. A replacement must use the same opaque continuation,
    /// prepared task context, shared delivery, provider/model/registration, scope and rules,
    /// a strict subset of the original static offering and a strictly smaller image quote.
    /// It grants no renewal of an original effect, human consent or observation deadline.
    /// Only one retry is admitted; a second denial remains truthful and terminal.
    /// The callback is cancelled on owner cancellation and bounded by the remaining
    /// current lease, at most thirty seconds, without renewing that lease.
    ///
    /// # Errors
    /// Return a safe refusal when current host configuration cannot produce the exact
    /// smaller offering. The SDK separately validates cleanup, source, fencing and quote.
    async fn replan_unstarted_static_offering(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _context: crate::AiUnstartedStaticOfferingReplan,
    ) -> Result<Option<AiSupervisedAgentTurnPlan>, AiError> {
        Ok(None)
    }
}
