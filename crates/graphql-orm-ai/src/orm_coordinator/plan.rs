//! Turn plans, rule checks for brokered static tools, and the host planner trait.

use async_trait::async_trait;

use crate::{
    AiAgentContinuation, AiError, AiProviderCallPlan, AiResolvedRuleSet, AiRunLease, AiScope,
    AiToolResultEgressRoute,
};

/// One host-planned provider turn for the read-only coordinator.
///
/// Construction proves either a truly tool-free initial chat request or custom
/// application tools with one structurally valid result-egress route, plus one
/// exact resolved-rule set. It does not authorize discovery, resolver
/// execution, provider egress, BYOK use, or spend; those decisions remain fresh
/// per turn/call.
pub struct AiReadOnlyAgentTurnPlan {
    provider_call: AiProviderCallPlan,
    mode: AiReadOnlyAgentTurnMode,
    rules: AiResolvedRuleSet,
    uses_byok: bool,
    provider_session: Option<crate::AiProviderSessionTurnPlan>,
    capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
}

pub(super) enum AiReadOnlyAgentTurnMode {
    ChatOnly,
    ApplicationTools(AiToolResultEgressRoute),
    ExperimentalDynamicTools(AiToolResultEgressRoute),
}

/// Whether the turn's hierarchical rules admit every reviewed static tool the
/// delivery turn brokers, exactly as they must admit an offered static read
/// tool. A brokered tool is reached through the broker's own fingerprint, so
/// without this check a rule that lists allowed tool fingerprints would not
/// apply to it.
pub(crate) fn brokered_static_tools_follow_rules(
    delivery: &crate::AiCapabilityDeliveryTurn,
    rules: &AiResolvedRuleSet,
) -> bool {
    delivery.brokered_static_tools_admitted(|fingerprint| {
        rules.constrain_tool(
            fingerprint,
            crate::ToolMaturity::ReadOnly,
            crate::AiApprovalRule::None,
        ) == Some(crate::AiApprovalRule::None)
    })
}

impl AiReadOnlyAgentTurnPlan {
    /// Binds a provider plan to current rule evidence and the server-selected
    /// route used for every exact application-tool result in that turn.
    ///
    /// `uses_byok` must be derived by the trusted planner from the selected
    /// credential profile. It is checked as a negative rule constraint and is
    /// not itself credential or provider authority.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if the provider plan has no validated
    /// application tools, its scope differs from the resolved-rule target, or
    /// the route is malformed.
    pub fn new(
        provider_call: AiProviderCallPlan,
        result_egress_route: AiToolResultEgressRoute,
        rules: AiResolvedRuleSet,
        uses_byok: bool,
    ) -> Result<Self, AiError> {
        if !provider_call.has_application_tools() || provider_call.scope() != rules.target_scope() {
            return Err(AiError::InvalidInput(
                "agent turn plan has no tools or exact rule binding".to_owned(),
            ));
        }
        result_egress_route.validate()?;
        Ok(Self {
            provider_call,
            mode: AiReadOnlyAgentTurnMode::ApplicationTools(result_egress_route),
            rules,
            uses_byok,
            provider_session: None,
            capability_delivery: None,
        })
    }

    /// Binds a truly tool-free initial provider call to current rule evidence.
    ///
    /// This mode has no application-tool result route, checkpoint, or
    /// continuation path. `uses_byok` must be derived by the trusted planner
    /// from the selected credential profile and remains only a negative rule
    /// constraint, not provider or credential authority.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the provider plan is an initial
    /// request with no application tools, provider-built-in tools, continuation,
    /// or tool-result input and its scope exactly matches the resolved-rule
    /// target.
    pub fn new_chat(
        provider_call: AiProviderCallPlan,
        rules: AiResolvedRuleSet,
        uses_byok: bool,
    ) -> Result<Self, AiError> {
        if !provider_call.is_tool_free_initial() || provider_call.scope() != rules.target_scope() {
            return Err(AiError::InvalidInput(
                "chat turn plan is not tool-free or exactly rule-bound".to_owned(),
            ));
        }
        Ok(Self {
            provider_call,
            mode: AiReadOnlyAgentTurnMode::ChatOnly,
            rules,
            uses_byok,
            provider_session: None,
            capability_delivery: None,
        })
    }

    /// Binds an initial provider-retained turn to the experimental
    /// coordinator-owned in-flight application-tool bridge.
    ///
    /// This mode is explicit and does not change [`Self::new`]. The selected
    /// provider must independently advertise and enable its reviewed dynamic
    /// tool protocol. The provider receives definitions and disclosure-safe
    /// results only; all execution remains under the ordinary coordinator.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the plan contains at least one
    /// application tool, is an initial provider-retained request without
    /// attachments, result input, reasoning summaries, or an output schema,
    /// is exactly rule-bound, and has a valid result-egress route. Validated
    /// provider built-ins may coexist with the application tools; their
    /// capability, egress, budget, and usage proofs remain independently
    /// enforced by the provider-call plan and executor.
    pub fn new_experimental_dynamic_tools(
        provider_call: AiProviderCallPlan,
        result_egress_route: AiToolResultEgressRoute,
        rules: AiResolvedRuleSet,
        uses_byok: bool,
    ) -> Result<Self, AiError> {
        if !provider_call.is_dynamic_tool_initial() || provider_call.scope() != rules.target_scope()
        {
            return Err(AiError::InvalidInput(
                "experimental dynamic-tool plan is not a closed initial request or exactly rule-bound"
                    .to_owned(),
            ));
        }
        result_egress_route.validate()?;
        Ok(Self {
            provider_call,
            mode: AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(result_egress_route),
            rules,
            uses_byok,
            provider_session: None,
            capability_delivery: None,
        })
    }

    /// Enables exact durable provider-session claim/create/resume for this
    /// turn.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the session descriptor exactly
    /// matches a provider-retained chat-only or experimental dynamic-tool
    /// provider call.
    pub fn with_provider_session(
        mut self,
        session: crate::AiProviderSessionTurnPlan,
    ) -> Result<Self, AiError> {
        if !self
            .provider_call
            .matches_provider_session_descriptor(session.descriptor())
            || !self.provider_call.uses_provider_retained_continuation()
            || !matches!(
                &self.mode,
                AiReadOnlyAgentTurnMode::ChatOnly
                    | AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(_)
            )
            || self.capability_delivery.as_ref().is_some_and(|delivery| {
                session.descriptor().registration_fingerprint()
                    != delivery.session_binding().fingerprint()
            })
        {
            return Err(AiError::InvalidInput(
                "provider-session plan does not match the exact provider call".to_owned(),
            ));
        }
        self.provider_session = Some(session);
        Ok(self)
    }

    /// Binds this turn to one crate-owned capability delivery surface.
    ///
    /// The coordinator refuses the turn unless the offered definitions are
    /// exactly the definitions the crate minted for the current delivery mode
    /// and compact index, so a host installs the surface and never authors it.
    /// Broker calls in the resulting turn are dispatched through the ordinary
    /// durable application-tool broker.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the plan offers exactly the
    /// crate-owned surface and carries an application-tool result route, and
    /// [`AiError::Forbidden`] when the turn's hierarchical rules do not admit
    /// every brokered static tool as an approval-free read tool.
    pub fn with_capability_delivery(
        mut self,
        delivery: crate::AiCapabilityDeliveryTurn,
    ) -> Result<Self, AiError> {
        if !brokered_static_tools_follow_rules(&delivery, &self.rules) {
            return Err(AiError::Forbidden);
        }
        if !delivery.matches_offered_tools(self.provider_call.offered_tools())
            || matches!(&self.mode, AiReadOnlyAgentTurnMode::ChatOnly)
            || self.provider_session.as_ref().is_some_and(|session| {
                session.descriptor().registration_fingerprint()
                    != delivery.session_binding().fingerprint()
            })
        {
            return Err(AiError::InvalidInput(
                "capability delivery surface does not match the exact provider call".to_owned(),
            ));
        }
        self.capability_delivery = Some(delivery);
        Ok(self)
    }

    pub(super) fn into_parts(
        self,
    ) -> (
        AiProviderCallPlan,
        AiScope,
        String,
        AiReadOnlyAgentTurnMode,
        AiResolvedRuleSet,
        bool,
        Option<crate::AiProviderSessionTurnPlan>,
        Option<crate::AiCapabilityDeliveryTurn>,
    ) {
        let scope = self.provider_call.scope().clone();
        let correlation_id = self.provider_call.correlation_id().to_owned();
        (
            self.provider_call,
            scope,
            correlation_id,
            self.mode,
            self.rules,
            self.uses_byok,
            self.provider_session,
            self.capability_delivery,
        )
    }

    pub(super) fn is_continuation(&self) -> bool {
        self.provider_call.is_continuation()
    }

    pub(super) fn scope(&self) -> &AiScope {
        self.provider_call.scope()
    }

    pub(super) fn rule_fingerprint(&self) -> &str {
        self.rules.fingerprint()
    }
}

/// Host-owned construction of exact initial and continuation provider plans.
///
/// Implementations select configuration, provider profile, model, context,
/// enabled tool definitions, current hierarchical-rule evidence, fresh
/// atomic-budget estimates, and exact egress manifests. Model output must never
/// select these values. Continuations must be consumed through
/// [`AiProviderCallPlan::new_continuation_with_tools`].
#[async_trait]
pub trait AiReadOnlyAgentTurnPlanner: Send + Sync {
    /// Builds the first turn for a newly running fenced attempt.
    ///
    /// # Errors
    ///
    /// Returns a safe library error when current configuration, context,
    /// budget estimates, or egress manifests cannot produce an exact plan.
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError>;

    /// Builds the next provider turn from the exact completed tool batch.
    ///
    /// `provider_turns` is the number of provider results already accepted by
    /// the bounded guard. The opaque continuation binds every call ID, result,
    /// transfer manifest, and prior provider response as one unit.
    ///
    /// # Errors
    ///
    /// Returns a safe library error when fresh configuration or proofs cannot
    /// produce an exactly chained continuation plan.
    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        continuation: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError>;

    /// Builds the next provider turn with the crate-owned capability delivery
    /// state that survived the preceding turn.
    ///
    /// Implementations adopting deferred capability delivery should override
    /// this method, call [`crate::AiCapabilityDeliveryTurn::current_surface`]
    /// after any client-deferred installation, and attach a clone of the same
    /// delivery turn to the returned plan. The default preserves existing
    /// planners that do not use capability delivery.
    ///
    /// # Errors
    ///
    /// Returns a safe library error when current configuration, context,
    /// budget estimates, egress manifests, or the updated exact capability
    /// surface cannot produce a continuation plan.
    async fn continuation_plan_with_capability_delivery(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        continuation: AiAgentContinuation,
        capability_delivery: Option<&crate::AiCapabilityDeliveryTurn>,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        let _ = capability_delivery;
        self.continuation_plan(lease, provider_turns, continuation)
            .await
    }
}
