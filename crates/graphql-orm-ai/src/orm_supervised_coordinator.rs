//! Bounded top-level coordination for sequential supervised mutations.

mod native;

use std::sync::Arc;

use agql_auth::Clock;
use async_trait::async_trait;
use time::Duration;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::run_state::planner_failure_code;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentCheckpointWriter,
    AiAgentLoopGuard, AiAgentLoopLimits, AiAgentLoopTurn, AiAgentProviderOutputWriter,
    AiAgentProviderTurnExecutor, AiAgentRecoveryPhase, AiAgentRuleResolver, AiAgentRunControl,
    AiApplicationToolCallContext, AiApprovalId, AiError, AiProviderCallPlan,
    AiRequestedConsequentialToolCall, AiResolvedRuleSet, AiRuleRunUsage, AiRunCompletion,
    AiRunLease, AiRunState, AiScope, AiSupervisedResumeOutcome, AiToolCallId,
    AiToolResultEgressRoute, OrmAiApplicationToolCallService, OrmAiConsequentialToolCallService,
    OrmAiCoordinatorCheckpointService, OrmAiSupervisedResumeService,
};

/// Deployment bounds for the sequential supervised coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSupervisedAgentCoordinatorLimits {
    loop_limits: AiAgentLoopLimits,
    heartbeat_interval: Duration,
    approval_ttl: Duration,
    recent_mfa_required: bool,
}

impl AiSupervisedAgentCoordinatorLimits {
    /// Creates supervised coordinator limits.
    ///
    /// The heartbeat interval must remain comfortably below the run-service
    /// lease TTL. Approval TTL is measured from durable staging, not provider
    /// planning time.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless heartbeat is positive
    /// and at most five minutes and approval TTL is positive and at most one
    /// day.
    pub fn new(
        loop_limits: AiAgentLoopLimits,
        heartbeat_interval: Duration,
        approval_ttl: Duration,
        recent_mfa_required: bool,
    ) -> Result<Self, AiError> {
        if !heartbeat_interval.is_positive()
            || heartbeat_interval > Duration::minutes(5)
            || !approval_ttl.is_positive()
            || approval_ttl > Duration::days(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid supervised coordinator limits".to_owned(),
            ));
        }
        Ok(Self {
            loop_limits,
            heartbeat_interval,
            approval_ttl,
            recent_mfa_required,
        })
    }
}

/// One host-planned provider turn exposing immutable classified tools.
///
/// The ordinary constructor admits mutation bindings; the explicit native
/// constructor also admits read-only tools in the same retained turn.
/// Construction binds the exact resolved-rule scope, registered tool contracts,
/// provider-retained continuation, and a valid server-owned result route. It
/// grants no provider, budget, egress, approval, mutation, or resolver authority.
pub struct AiSupervisedAgentTurnPlan {
    provider_call: AiProviderCallPlan,
    provider_session: Option<crate::AiProviderSessionTurnPlan>,
    result_egress_route: AiToolResultEgressRoute,
    rules: AiResolvedRuleSet,
    uses_byok: bool,
    native: bool,
    capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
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
    fn test_with_provider_session(mut self, session: crate::AiProviderSessionTurnPlan) -> Self {
        self.provider_session = Some(session);
        self
    }

    fn is_continuation(&self) -> bool {
        self.provider_call.is_continuation()
    }

    fn into_parts(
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

fn plan_binding(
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

/// Durable wait created for one provider-requested supervised mutation.
#[derive(Clone, Debug)]
pub struct AiSupervisedApprovalWait {
    approval_id: AiApprovalId,
    tool_call_id: AiToolCallId,
    lease: AiRunLease,
}

impl AiSupervisedApprovalWait {
    fn from_requested(requested: AiRequestedConsequentialToolCall) -> Self {
        Self {
            approval_id: requested.approval_id(),
            tool_call_id: requested.tool_call_id(),
            lease: requested.into_lease(),
        }
    }

    /// Exact pending approval.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Exact staged consequential tool call.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Durable waiting lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }
}

/// Approval-staging boundary used by the coordinator.
#[async_trait]
pub trait AiAgentSupervisedApprovalStager: Send + Sync {
    /// Stages one exact provider-requested mutation for human review.
    ///
    /// # Errors
    ///
    /// Returns a safe error for invalid tool count/binding, preview or current
    /// authorization denial, protection failure, or persistence ambiguity.
    async fn stage(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiSupervisedApprovalWait, AiError>;
}

/// Fenced execution boundary for one generated automatic mutation.
#[async_trait]
pub trait AiAgentAutomaticMutationExecutor: Send + Sync {
    /// Persists the pre-effect fence, executes once, and converges every
    /// post-effect ambiguity to `RecoveryRequired`.
    async fn execute(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError>;
}

#[async_trait]
impl AiAgentAutomaticMutationExecutor for OrmAiApplicationToolCallService {
    async fn execute(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
        self.execute_automatic_mutation(lease, result, context, route)
            .await
    }
}

#[async_trait]
impl AiAgentSupervisedApprovalStager for OrmAiConsequentialToolCallService {
    async fn stage(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiSupervisedApprovalWait, AiError> {
        self.request_approval(lease, result, context, expires_at, recent_mfa_required)
            .await
            .map(AiSupervisedApprovalWait::from_requested)
    }
}

/// Exact classified-mutation checkpoint selected from durable checkpoint
/// metadata before protected state is opened.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AiAdoptedClassifiedMutationBatch {
    /// One approved one-shot mutation result.
    Supervised(AiAdoptedSupervisedToolBatch),
    /// One explicitly automatic mutation result.
    Automatic(AiAdoptedAutomaticMutationBatch),
    /// One bounded replayable-subscription result. The next provider turn
    /// remains subject to the same classified mutation policy as every other
    /// supervised-coordinator turn.
    Subscription(crate::AiAdoptedReadOnlyToolBatch),
}

/// Protected supervised-checkpoint adoption and one-shot consumption.
#[async_trait]
pub trait AiAgentSupervisedCheckpointControl: Send + Sync {
    /// Selects and opens the exact classified checkpoint kind.
    ///
    /// # Errors
    ///
    /// Returns a safe error for a missing, unknown, malformed, or unauthorized
    /// linked checkpoint. Implementations must never reinterpret a failed
    /// proof as another checkpoint kind.
    async fn adopt_classified(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        if let Some(adopted) = self.adopt(lease).await? {
            return Ok(Some(AiAdoptedClassifiedMutationBatch::Supervised(adopted)));
        }
        if let Some(adopted) = self.adopt_automatic(lease).await? {
            return Ok(Some(AiAdoptedClassifiedMutationBatch::Automatic(adopted)));
        }
        self.adopt_subscription(lease)
            .await
            .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Subscription))
    }

    /// Reports whether an [`AiError::EgressDenied`] returned by
    /// [`Self::adopt_classified`] already durably closed the subscription
    /// wait, adoption, tool call, step, and run with terminal code
    /// `subscription_egress_denied`.
    ///
    /// This method is required with no default implementation so every adapter
    /// decides it explicitly: an adapter that resumes no durable waits returns
    /// `Ok(false)`; the bundled durable-wait adapter verifies durable closure
    /// for the exact lease; and any wrapper around a durable-wait adapter must
    /// forward this call to the inner adapter. Otherwise the coordinator would
    /// attempt a second terminal `RecoveryRequired` transition against a run
    /// already closed as `Failed`, surfacing `AiError::Conflict` and reporting
    /// `LeaseLost` to provider cleanup.
    ///
    /// # Errors
    ///
    /// Returns a safe error if the durable closure check cannot be read.
    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError>;

    /// Reopens the exact linked supervised result under current authority.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed, stale, unauthorized, or unprovable
    /// protected checkpoint state.
    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError>;

    /// Consumes the exact adoption proof before provider transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the proof remains linked through the
    /// current row-version fence.
    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError>;

    /// Reopens an exact completed automatic-mutation result under current
    /// authority.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed, stale, unauthorized, or unprovable
    /// protected checkpoint state.
    async fn adopt_automatic(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        Ok(None)
    }

    /// Consumes an exact automatic-mutation checkpoint before provider
    /// transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the proof remains linked through the
    /// current row-version fence.
    async fn consume_automatic(
        &self,
        _lease: &AiRunLease,
        _adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    /// Reopens one exact bounded subscription-wait result.
    async fn adopt_subscription(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        Ok(None)
    }

    /// Consumes one subscription adoption before provider transport.
    async fn consume_subscription(
        &self,
        _lease: &AiRunLease,
        _adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    /// Final admission of the durable-wait results a provider turn delivers
    /// or replays.
    ///
    /// The coordinator calls this before every provider turn, after
    /// cancellation, rule resolution and (for the supervised coordinator)
    /// provider-session reclaim, with no await between its answer and the
    /// hand-off to the provider executor. A returned result that the turn
    /// would deliver now fails the run with the result's code; one in
    /// stateless replay history is replaced with a fixed withheld marker.
    /// It is required so every adapter decides it explicitly: an adapter
    /// that resumes no durable waits returns no results; the durable-wait
    /// adapters re-admit every adopted broker-routed wait, and an adapter
    /// that wraps one must delegate to it.
    ///
    /// # Errors
    ///
    /// Returns a safe error when admission cannot be decided; the
    /// coordinator then fails the run closed.
    async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError>;
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for OrmAiCoordinatorCheckpointService {
    /// The canonical adapter resumes no durable waits, so it withholds no
    /// subscription result.
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt_classified(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        self.adopt_classified_mutation_batch(lease).await
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        self.adopt_supervised_tool_batch(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.consume_supervised_before_provider(lease, adopted)
            .await
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        self.adopt_automatic_mutation_batch(lease).await
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.consume_automatic_mutation_before_provider(lease, adopted)
            .await
    }
}

/// Approved-wait execution boundary used by the top-level coordinator.
#[async_trait]
pub trait AiAgentSupervisedResumeExecutor: Send + Sync {
    /// Executes and protects one exact approved claim without provider I/O.
    ///
    /// # Errors
    ///
    /// Returns a safe error before resolver ambiguity for stale or denied
    /// evidence; consequential ambiguity is returned durably in the outcome.
    async fn resume(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedResumeOutcome, AiError>;
}

#[async_trait]
impl AiAgentSupervisedResumeExecutor for OrmAiSupervisedResumeService {
    async fn resume(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedResumeOutcome, AiError> {
        self.execute_claimed(claim).await
    }
}

/// Durable result of one supervised coordinator invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSupervisedAgentRunOutcome {
    /// Final assistant output and terminal run completion are durable.
    Completed {
        /// Persisted assistant message.
        message_id: Uuid,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Completed/requested application-tool count.
        total_tool_calls: u32,
    },
    /// One exact mutation is durably waiting for a human decision.
    WaitingApproval {
        /// Pending approval.
        approval_id: AiApprovalId,
        /// Staged consequential tool call.
        tool_call_id: AiToolCallId,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Requested application-tool count.
        total_tool_calls: u32,
    },
    /// A proof/configuration failure was durably classified as safe failure.
    Failed {
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Completed/requested application-tool count.
        total_tool_calls: u32,
    },
    /// The owner cancellation fence won and no later provider continuation
    /// was admitted.
    Cancelled {
        /// Accepted provider-turn count before cancellation.
        provider_turns: u32,
        /// Completed/requested application-tool count before cancellation.
        total_tool_calls: u32,
    },
    /// An external boundary was durably closed for privileged recovery.
    RecoveryRequired {
        /// Ambiguous phase.
        phase: AiAgentRecoveryPhase,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Completed/requested application-tool count.
        total_tool_calls: u32,
    },
}

/// Top-level coordinator for sequential, human-approved mutations.
///
/// Each provider turn may finish normally or request exactly one supervised
/// mutation. The coordinator checkpoints the provider turn before staging a
/// server-previewed approval and returns without heartbeating the human wait.
/// A later approved claim executes through [`OrmAiSupervisedResumeService`],
/// adopts the exact protected result, consumes it once before transport, and
/// continues. Read-only, mixed, parallel, stateless, autonomous, and
/// model-authored GraphQL tool paths remain closed.
pub struct AiSupervisedAgentCoordinator {
    run_control: Arc<dyn AiAgentRunControl>,
    provider_executor: Arc<dyn AiAgentProviderTurnExecutor>,
    output_writer: Arc<dyn AiAgentProviderOutputWriter>,
    checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
    checkpoint_control: Arc<dyn AiAgentSupervisedCheckpointControl>,
    approval_stager: Arc<dyn AiAgentSupervisedApprovalStager>,
    automatic_executor: Arc<dyn AiAgentAutomaticMutationExecutor>,
    resume_executor: Arc<dyn AiAgentSupervisedResumeExecutor>,
    rule_resolver: Arc<dyn AiAgentRuleResolver>,
    planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
    clock: Arc<dyn Clock>,
    limits: AiSupervisedAgentCoordinatorLimits,
    provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
    native_services: Option<Arc<native::NativeServices>>,
}

// A definitely unstarted replacement is a new polling pass, not a nested
// invocation retaining the first pass's entire frame and local proofs.
struct UnstartedTurnRetry {
    lease: AiRunLease,
    guard: AiAgentLoopGuard,
    plan: AiSupervisedAgentTurnPlan,
    rule_usage: AiRuleRunUsage,
}

enum SupervisedTurnStep {
    Finished(AiSupervisedAgentRunOutcome),
    Retry(Box<UnstartedTurnRetry>),
}

impl AiSupervisedAgentCoordinator {
    /// Creates the supervised coordinator from proof-preserving boundaries.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_control: Arc<dyn AiAgentRunControl>,
        provider_executor: Arc<dyn AiAgentProviderTurnExecutor>,
        output_writer: Arc<dyn AiAgentProviderOutputWriter>,
        checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
        checkpoint_control: Arc<dyn AiAgentSupervisedCheckpointControl>,
        approval_stager: Arc<dyn AiAgentSupervisedApprovalStager>,
        automatic_executor: Arc<dyn AiAgentAutomaticMutationExecutor>,
        resume_executor: Arc<dyn AiAgentSupervisedResumeExecutor>,
        rule_resolver: Arc<dyn AiAgentRuleResolver>,
        planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
        clock: Arc<dyn Clock>,
        limits: AiSupervisedAgentCoordinatorLimits,
    ) -> Self {
        Self {
            run_control,
            provider_executor,
            output_writer,
            checkpoint_writer,
            checkpoint_control,
            approval_stager,
            automatic_executor,
            resume_executor,
            rule_resolver,
            planner,
            clock,
            limits,
            provider_session_service: None,
            native_services: None,
        }
    }

    /// Enables retained-session execution, wait reclaim, and terminal commit.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    /// Enables the explicit mixed native lifecycle with protected candidate and checkpoint services.
    #[must_use]
    pub fn with_classified_native_tools(
        mut self,
        applications: Arc<OrmAiApplicationToolCallService>,
        consequential: Arc<OrmAiConsequentialToolCallService>,
        checkpoints: Arc<OrmAiCoordinatorCheckpointService>,
    ) -> Self {
        self.native_services = Some(Arc::new(native::NativeServices {
            applications,
            consequential,
            checkpoints,
        }));
        self
    }

    async fn invalidate_result_provider_session(
        &self,
        result: &crate::AiProviderCallResult,
        reason: &str,
    ) {
        if let (Some(service), Some(claim)) = (
            &self.provider_session_service,
            result.provider_session_claim(),
        ) {
            let _ = service.require_cleanup(claim, reason).await;
        }
    }

    /// Starts a fresh or checkpoint-requeued claim and advances one turn.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale claim, lost fence, or failure to durably
    /// classify an otherwise safe failure/recovery outcome.
    pub async fn execute_claimed(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let result = crate::orm_support::heap_future(|| self.execute_claimed_inner(claimed)).await;
        self.close_provider_run(claimed, &result).await;
        result
    }

    async fn execute_claimed_inner(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let lease = self.run_control.start(claimed).await?;
        if self.run_control.cancellation(&lease).await?.is_some() {
            return Ok(AiSupervisedAgentRunOutcome::Cancelled {
                provider_turns: 0,
                total_tool_calls: 0,
            });
        }
        if lease.latest_checkpoint_id().is_some() {
            let adopted = self.checkpoint_control.adopt_classified(&lease).await;
            match adopted {
                Ok(Some(AiAdoptedClassifiedMutationBatch::Supervised(adopted))) => {
                    self.continue_from_adopted(lease, adopted).await
                }
                Ok(Some(AiAdoptedClassifiedMutationBatch::Automatic(adopted))) => {
                    self.continue_from_automatic(lease, adopted).await
                }
                Ok(Some(AiAdoptedClassifiedMutationBatch::Subscription(adopted))) => {
                    self.continue_from_subscription(lease, adopted).await
                }
                Err(AiError::EgressDenied)
                    if self
                        .checkpoint_control
                        .subscription_adoption_egress_denied_closed(&lease)
                        .await? =>
                {
                    Ok(AiSupervisedAgentRunOutcome::Failed {
                        provider_turns: 0,
                        total_tool_calls: 0,
                    })
                }
                Ok(None) | Err(_) => {
                    let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        crate::orm_coordinator::adoption_failure_code(
                            &adopted,
                            "classified_mutation_checkpoint_adoption_failed",
                        ),
                        None,
                    )
                    .await
                }
            }
        } else {
            let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
            let plan = match self.planner.initial_plan(&lease).await {
                Ok(plan) if !plan.is_continuation() => plan,
                Err(error) => {
                    let code =
                        planner_failure_code(&lease, "supervised_initial_plan_failed", &error);
                    return self.finish_failed(&lease, &guard, &code).await;
                }
                Ok(_) => {
                    let code = "supervised_initial_plan_phase_invalid";
                    tracing::warn!(
                        run_id = %lease.run_id().0,
                        code,
                        "AI run planner returned a continuation for an initial turn"
                    );
                    return self.finish_failed(&lease, &guard, code).await;
                }
            };
            self.execute_turn(
                lease,
                guard,
                plan,
                AiRuleRunUsage::default(),
                None,
                None,
                None,
            )
            .await
        }
    }

    /// Executes one exact approved claim and advances its next provider turn.
    ///
    /// The mutation is executed and checkpointed before any provider call. A
    /// recovery-required mutation outcome is returned without replay.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale/denied pre-execution evidence, lost
    /// fencing, or failure to persist a terminal classification.
    pub async fn execute_approved_claim(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let result =
            crate::orm_support::heap_future(|| self.execute_approved_claim_inner(claim)).await;
        self.close_provider_run(claim.lease(), &result).await;
        result
    }

    async fn close_provider_run(
        &self,
        lease: &AiRunLease,
        result: &Result<AiSupervisedAgentRunOutcome, AiError>,
    ) {
        use crate::AiProviderRunCloseReason;
        let reason = match result {
            Ok(AiSupervisedAgentRunOutcome::Completed { .. }) => {
                AiProviderRunCloseReason::Completed
            }
            Ok(AiSupervisedAgentRunOutcome::WaitingApproval { .. }) => {
                AiProviderRunCloseReason::Parked
            }
            Ok(AiSupervisedAgentRunOutcome::Failed { .. }) => AiProviderRunCloseReason::Failed,
            Ok(AiSupervisedAgentRunOutcome::Cancelled { .. }) => {
                AiProviderRunCloseReason::Cancelled
            }
            Ok(AiSupervisedAgentRunOutcome::RecoveryRequired { .. }) => {
                AiProviderRunCloseReason::RecoveryRequired
            }
            Err(_) => AiProviderRunCloseReason::LeaseLost,
        };
        // Inner execution has settled its durable outcome/checkpoint before
        // releasing this exact attempt's process. Closing does not delete its
        // retained cursor or grant permission to replay tools. A later claim
        // reopens the persisted continuation under its fresh authorization.
        // As in the read-only coordinator, cleanup cannot rewrite the durable
        // outcome, and each adapter retains its bounded kill-on-drop fallback.
        let _ = self.provider_executor.close_run(lease, reason).await;
    }

    async fn execute_approved_claim_inner(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let resumed = self.resume_executor.resume(claim).await?;
        if let AiSupervisedResumeOutcome::RecoveryRequired {
            provider_turns,
            total_tool_calls,
            ..
        } = resumed
        {
            return Ok(AiSupervisedAgentRunOutcome::RecoveryRequired {
                phase: AiAgentRecoveryPhase::ApplicationTool,
                provider_turns,
                total_tool_calls,
            });
        }
        let checkpointed = resumed.checkpointed().ok_or(AiError::Conflict)?;
        let lease = checkpointed.lease().clone();
        let adopted = match self.checkpoint_control.adopt(&lease).await {
            Ok(Some(adopted)) => adopted,
            Ok(None) | Err(_) => {
                return self
                    .finish_recovery_counts(
                        &lease,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "supervised_checkpoint_adoption_failed",
                        None,
                        checkpointed.provider_turns(),
                        checkpointed.total_tool_calls(),
                    )
                    .await;
            }
        };
        self.continue_from_adopted(lease, adopted).await
    }

    async fn continue_from_adopted(
        &self,
        lease: AiRunLease,
        adopted: AiAdoptedSupervisedToolBatch,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let reference = adopted.continuation().chain_reference()?;
        let guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            self.limits.loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )?;
        let plan = match self
            .planner
            .continuation_plan(
                &lease,
                adopted.provider_turns(),
                adopted.continuation().clone(),
            )
            .await
        {
            Ok(plan)
                if plan.is_continuation()
                    && plan.provider_call.scope() == adopted.scope()
                    && plan.rules.fingerprint() == adopted.rule_fingerprint() =>
            {
                plan
            }
            Err(error) => {
                let code =
                    planner_failure_code(&lease, "supervised_continuation_plan_failed", &error);
                return self.finish_failed(&lease, &guard, &code).await;
            }
            Ok(_) => {
                return self
                    .finish_failed(&lease, &guard, "supervised_continuation_plan_invalid")
                    .await;
            }
        };
        let usage = adopted.rule_usage();
        self.execute_turn(lease, guard, plan, usage, Some(&adopted), None, None)
            .await
    }

    async fn continue_from_automatic(
        &self,
        lease: AiRunLease,
        adopted: AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let reference = adopted.continuation().chain_reference()?;
        let guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            self.limits.loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )?;
        let plan = match self
            .planner
            .continuation_plan(
                &lease,
                adopted.provider_turns(),
                adopted.continuation().clone(),
            )
            .await
        {
            Ok(plan)
                if plan.is_continuation()
                    && plan.provider_call.scope() == adopted.scope()
                    && plan.rules.fingerprint() == adopted.rule_fingerprint() =>
            {
                plan
            }
            Err(error) => {
                let code =
                    planner_failure_code(&lease, "automatic_continuation_plan_failed", &error);
                return self.finish_failed(&lease, &guard, &code).await;
            }
            Ok(_) => {
                return self
                    .finish_failed(&lease, &guard, "automatic_continuation_plan_invalid")
                    .await;
            }
        };
        let usage = adopted.rule_usage();
        self.execute_turn(lease, guard, plan, usage, None, Some(&adopted), None)
            .await
    }

    async fn continue_from_subscription(
        &self,
        lease: AiRunLease,
        adopted: crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let reference = adopted.continuation().chain_reference()?;
        let guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            self.limits.loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )?;
        let plan = match self
            .planner
            .continuation_plan(
                &lease,
                adopted.provider_turns(),
                adopted.continuation().clone(),
            )
            .await
        {
            Ok(plan)
                if plan.is_continuation()
                    && plan.provider_call.scope() == adopted.scope()
                    && plan.rules.fingerprint() == adopted.rule_fingerprint() =>
            {
                plan
            }
            Err(error) => {
                let code =
                    planner_failure_code(&lease, "subscription_continuation_plan_failed", &error);
                return self.finish_failed(&lease, &guard, &code).await;
            }
            Ok(_) => {
                return self
                    .finish_failed(&lease, &guard, "subscription_continuation_plan_invalid")
                    .await;
            }
        };
        let usage = adopted.rule_usage();
        self.execute_turn(lease, guard, plan, usage, None, None, Some(&adopted))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_turn(
        &self,
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        mut plan: AiSupervisedAgentTurnPlan,
        mut rule_usage: AiRuleRunUsage,
        mut adopted: Option<&AiAdoptedSupervisedToolBatch>,
        mut adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        mut adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let mut retried = false;
        loop {
            let step = self
                .boxed_turn_step(
                    lease,
                    guard,
                    plan,
                    rule_usage,
                    adopted.take(),
                    adopted_automatic.take(),
                    adopted_subscription.take(),
                    !retried,
                )
                .await?;
            match step {
                SupervisedTurnStep::Finished(outcome) => return Ok(outcome),
                SupervisedTurnStep::Retry(next) => {
                    if retried {
                        return Err(AiError::Conflict);
                    }
                    let UnstartedTurnRetry {
                        lease: next_lease,
                        guard: next_guard,
                        plan: next_plan,
                        rule_usage: next_usage,
                    } = *next;
                    lease = next_lease;
                    guard = next_guard;
                    plan = next_plan;
                    rule_usage = next_usage;
                    retried = true;
                }
            }
        }
    }

    // Construct a pass here, then release construction temporaries before
    // polling it. The driver drops a complete pass before one replacement.
    #[allow(clippy::too_many_arguments)]
    fn boxed_turn_step<'a>(
        &'a self,
        lease: AiRunLease,
        guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        rule_usage: AiRuleRunUsage,
        adopted: Option<&'a AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&'a AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&'a crate::AiAdoptedReadOnlyToolBatch>,
        allow_unstarted_retry: bool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SupervisedTurnStep, AiError>> + Send + 'a>,
    > {
        crate::orm_support::heap_future(|| {
            self.execute_turn_step(
                lease,
                guard,
                plan,
                rule_usage,
                adopted,
                adopted_automatic,
                adopted_subscription,
                allow_unstarted_retry,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_turn_step(
        &self,
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        mut rule_usage: AiRuleRunUsage,
        adopted: Option<&AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
        allow_unstarted_retry: bool,
    ) -> Result<SupervisedTurnStep, AiError> {
        if !guard.can_begin_provider_turn() {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_provider_turn_limit_reached")
            })
            .await)
                .map(SupervisedTurnStep::Finished);
        }
        let native_mode = plan.native;
        let (
            mut provider_plan,
            provider_session,
            scope,
            correlation_id,
            route,
            planned_rules,
            uses_byok,
            capability_delivery,
        ) = plan.into_parts();
        let resolution = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(&lease, &scope)
        })
        .await
        {
            Ok(resolution) if resolution.rules().fingerprint() == planned_rules.fingerprint() => {
                resolution
            }
            _ => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_plan_stale")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        let started_usage = match rule_usage.validate(&resolution) {
            Ok(usage) => usage,
            Err(_) => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_duration_exceeded")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        if (if native_mode {
            provider_plan.project_classified_rule_usage(&resolution, started_usage, uses_byok)
        } else {
            provider_plan.project_supervised_rule_usage(&resolution, started_usage, uses_byok)
        })
        .is_err()
        {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_rule_plan_denied")
            })
            .await)
                .map(SupervisedTurnStep::Finished);
        }
        rule_usage = started_usage;
        if let Some(adopted) = adopted {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control.consume(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "supervised_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            let final_rules = match crate::orm_support::heap_future(|| {
                self.rule_resolver.resolve_rules(&lease, &scope)
            })
            .await
            {
                Ok(current)
                    if current.rules().fingerprint() == planned_rules.fingerprint()
                        && rule_usage.validate(&current).is_ok() =>
                {
                    current
                }
                _ => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(&lease, &guard, "supervised_rule_changed_after_consume")
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            if (if native_mode {
                provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
            } else {
                provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
            })
            .is_err()
            {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_denied_after_consume")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        } else if let Some(adopted) = adopted_automatic {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control.consume_automatic(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "automatic_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            let final_rules = match crate::orm_support::heap_future(|| {
                self.rule_resolver.resolve_rules(&lease, &scope)
            })
            .await
            {
                Ok(current)
                    if current.rules().fingerprint() == planned_rules.fingerprint()
                        && rule_usage.validate(&current).is_ok() =>
                {
                    current
                }
                _ => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(&lease, &guard, "automatic_rule_changed_after_consume")
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            if (if native_mode {
                provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
            } else {
                provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
            })
            .is_err()
            {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "automatic_rule_denied_after_consume")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        } else if let Some(adopted) = adopted_subscription {
            let consumed = crate::orm_support::heap_future(|| {
                self.checkpoint_control
                    .consume_subscription(&lease, adopted)
            })
            .await;
            lease = match consumed {
                Ok(renewed) => renewed,
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            crate::orm_coordinator::adoption_failure_code(
                                &consumed,
                                "subscription_checkpoint_consumption_failed",
                            ),
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            let final_rules = match crate::orm_support::heap_future(|| {
                self.rule_resolver.resolve_rules(&lease, &scope)
            })
            .await
            {
                Ok(current)
                    if current.rules().fingerprint() == planned_rules.fingerprint()
                        && rule_usage.validate(&current).is_ok() =>
                {
                    current
                }
                _ => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(
                            &lease,
                            &guard,
                            "subscription_rule_changed_after_consume",
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            if (if native_mode {
                provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
            } else {
                provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
            })
            .is_err()
            {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "subscription_rule_denied_after_consume")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        }
        let unstarted_replan = if native_mode && allow_unstarted_retry {
            capability_delivery
                .as_ref()
                .zip(provider_session.as_ref())
                .and_then(|(delivery, session)| {
                    crate::AiUnstartedStaticOfferingReplan::prepare(
                        &provider_plan,
                        delivery,
                        session,
                    )
                })
        } else {
            None
        };
        let classified_bindings = provider_plan.clone();
        let resumed_checkpoint =
            adopted.is_some() || adopted_automatic.is_some() || adopted_subscription.is_some();
        let reclaimed = if resumed_checkpoint && provider_session.is_some() {
            let Some(service) = &self.provider_session_service else {
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_reclaim_service_unavailable",
                        None,
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            };
            match crate::orm_support::heap_future(|| service.reclaim_after_wait(&lease)).await {
                Ok(claim) => Some((service.clone(), claim)),
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "provider_session_wait_reclaim_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            }
        } else {
            None
        };
        // The authoritative final admission of every durable-wait result
        // this turn delivers or replays: after rule resolution, consumption
        // and provider-session reclaim, and with nothing awaited between its
        // answer and the provider executor below.
        let subscription_admission = crate::orm_support::heap_future(|| {
            self.checkpoint_control.admit_subscription_results(&lease)
        })
        .await;
        if let Err(code) = crate::orm_coordinator::apply_subscription_admission(
            subscription_admission,
            &mut provider_plan,
            &mut guard,
        ) {
            if let Some((service, claim)) = &reclaimed {
                let _ = crate::orm_support::heap_future(|| {
                    service.require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                })
                .await;
            }
            return (crate::orm_support::heap_future(|| self.finish_failed(&lease, &guard, code))
                .await)
                .map(SupervisedTurnStep::Finished);
        }
        let native_execution = if native_mode {
            let services = self
                .native_services
                .clone()
                .ok_or(AiError::RuntimeNotReady)?;
            if provider_session.is_none() {
                return Err(AiError::Conflict);
            }
            Some(Arc::new(native::NativeExecution {
                services,
                run_control: self.run_control.clone(),
                rules: self.rule_resolver.clone(),
                scope: scope.clone(),
                correlation: correlation_id.clone(),
                route: route.clone(),
                fingerprint: planned_rules.fingerprint().to_owned(),
                turn: guard.provider_turns(),
                maximum_calls: guard.remaining_tool_capacity(),
                plan: provider_plan.clone(),
                capability_delivery,
                state: Mutex::new(native::NativeState {
                    usage: rule_usage,
                    calls: 0,
                    pending: None,
                    failure_lease: None,
                }),
            }))
        } else {
            None
        };
        let provider_result = if let Some(session_plan) = provider_session {
            let Some(service) = &self.provider_session_service else {
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_service_unavailable",
                        None,
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            };
            // Provider execution nests reset, cleanup and generated fenced writes.
            // Heap-pin its state so those frames do not accumulate with this step.
            crate::orm_support::heap_future(|| {
                self.execute_retained_provider_with_heartbeats(
                    &mut lease,
                    provider_plan,
                    session_plan,
                    service.clone(),
                    native_execution.clone().map(|execution| {
                        execution as Arc<dyn crate::AiProviderDynamicToolExecution>
                    }),
                )
            })
            .await
        } else {
            crate::orm_support::heap_future(|| {
                self.execute_provider_with_heartbeats(&mut lease, provider_plan)
            })
            .await
        };
        let result = match provider_result {
            Ok(result) => {
                // Before any later check can fail the turn: the provider
                // already holds the response.
                crate::orm_support::heap_future(|| {
                    self.run_control
                        .record_retained_provider_response(&lease, &result)
                })
                .await?;
                result
            }
            Err(SupervisedProviderTurnFailure::Provider) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                    .await?
                    .is_some()
                {
                    return Ok(SupervisedTurnStep::Finished(
                        AiSupervisedAgentRunOutcome::Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        },
                    ));
                }
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_uncertain",
                        None,
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::BudgetDenied) => {
                if let Some(context) = unstarted_replan {
                    // The completed execution future owns no transport/effect. Release every
                    // SDK clone before offering mutable static configuration to the host.
                    drop(classified_bindings);
                    drop(native_execution);
                    if context.ready_for_callback().is_err() {
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderTurn,
                                "unstarted_static_offering_plan_still_frozen",
                                None,
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                    if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                        .await?
                        .is_some()
                    {
                        return Ok(SupervisedTurnStep::Finished(
                            AiSupervisedAgentRunOutcome::Cancelled {
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            },
                        ));
                    }
                    let cleanup_is_current = if let Some(service) = &self.provider_session_service {
                        let now = self.clock.now();
                        crate::orm_support::heap_future(|| {
                            context.validate_unstarted_cleanup(&lease, service.as_ref(), now)
                        })
                        .await
                        .is_ok()
                    } else {
                        false
                    };
                    if !cleanup_is_current {
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderTurn,
                                "unstarted_static_offering_cleanup_not_proved",
                                None,
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                    let replacement = crate::orm_support::heap_future(|| {
                        self.replan_unstarted_static_offering_bounded(
                            &lease,
                            guard.provider_turns(),
                            &context,
                        )
                    })
                    .await;
                    if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                        .await?
                        .is_some()
                    {
                        return Ok(SupervisedTurnStep::Finished(
                            AiSupervisedAgentRunOutcome::Cancelled {
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            },
                        ));
                    }
                    let replacement = match replacement {
                        Ok(replacement) => replacement,
                        Err(_) => {
                            return (crate::orm_support::heap_future(|| {
                                self.finish_failed(
                                    &lease,
                                    &guard,
                                    "unstarted_static_offering_replan_refused",
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        }
                    };
                    if let Some(next) = replacement {
                        if !next.native
                            || next.uses_byok != uses_byok
                            || next.result_egress_route != route
                            || next.rules.fingerprint() != planned_rules.fingerprint()
                            || next
                                .capability_delivery
                                .as_ref()
                                .zip(next.provider_session.as_ref())
                                .is_none_or(|(delivery, session)| {
                                    context
                                        .validate_replacement(
                                            &next.provider_call,
                                            delivery,
                                            session,
                                        )
                                        .is_err()
                                })
                        {
                            return (crate::orm_support::heap_future(|| {
                                self.finish_failed(
                                    &lease,
                                    &guard,
                                    "unstarted_static_offering_replan_invalid",
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        }
                        // The original checkpoint was already consumed; the replacement pass only
                        // prices/discloses the same continuation and never consumes or invokes it again.
                        return Ok(SupervisedTurnStep::Retry(Box::new(UnstartedTurnRetry {
                            lease,
                            guard,
                            plan: next,
                            rule_usage,
                        })));
                    }
                }
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // A pre-transport reservation denial is certain and local: it
                // consumed no provider turn and left no reservation held.
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_budget_denied")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::PreTransportProvider) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // The adapter proved that no business turn crossed the
                // provider boundary. The reservation has already been
                // released and retained-session cleanup, when applicable,
                // has been durably fenced by the call executor.
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_pre_transport_failed")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::StatelessNativeItemRejected) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_native_item_rejected")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::LeaseLost(error)) => return Err(error),
        };
        if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
            .await?
            .is_some()
        {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    &result,
                    "provider_session_cancelled_after_turn",
                )
            })
            .await;
            return Ok(SupervisedTurnStep::Finished(
                AiSupervisedAgentRunOutcome::Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                },
            ));
        }
        let observed = match guard.observe_provider_turn(&result) {
            Ok(observed) => observed,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_turn_binding_failed",
                    )
                })
                .await;
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_binding_failed",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        let current_rules = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(&lease, &scope)
        })
        .await
        {
            Ok(current) if current.rules().fingerprint() == planned_rules.fingerprint() => current,
            _ => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_rule_changed_after_provider",
                    )
                })
                .await;
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_rule_changed_after_provider",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        if let Some(execution) = &native_execution {
            rule_usage = execution.state.lock().await.usage;
        }
        rule_usage = match rule_usage.accept_provider_with_web_searches(
            result.usage(),
            result.builtin_usage().web_search_calls(),
            &current_rules,
        ) {
            Ok(usage) => usage,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_rule_budget_exceeded",
                    )
                })
                .await;
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_rule_budget_exceeded",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        if let Some(execution) = &native_execution {
            let pending = execution.state.lock().await.pending.clone();
            if let Some(pending) = pending {
                // Keep generated-write finalization out of every turn frame.
                let prepared = crate::orm_support::heap_future(|| async {
                    let renewed = crate::orm_support::heap_future(|| {
                        execution
                            .services
                            .checkpoints
                            .persist_native_approval_provider_turn(
                                &lease,
                                &result,
                                &pending,
                                &scope,
                                &correlation_id,
                                &route,
                                &planned_rules,
                                rule_usage,
                                guard.provider_turns(),
                                guard.total_tool_calls(),
                            )
                    })
                    .await?;
                    lease = renewed;
                    let expires = self
                        .clock
                        .now()
                        .checked_add(self.limits.approval_ttl)
                        .ok_or(AiError::PersistenceFailed)?;
                    crate::orm_support::heap_future(|| {
                        execution.services.consequential.finalize_prepared_approval(
                            &lease,
                            &result,
                            &pending,
                            expires,
                            self.limits.recent_mfa_required,
                        )
                    })
                    .await
                })
                .await;
                return (match prepared {
                    Ok(wait) if wait.lease().state() == AiRunState::WaitingApproval => {
                        Ok(AiSupervisedAgentRunOutcome::WaitingApproval {
                            approval_id: wait.approval_id(),
                            tool_call_id: wait.tool_call_id(),
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        })
                    }
                    _ => {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "native_approval_finalization_uncertain",
                            )
                        })
                        .await;
                        crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ApplicationTool,
                                "native_approval_finalization_uncertain",
                                result.provider_response_id(),
                            )
                        })
                        .await
                    }
                })
                .map(SupervisedTurnStep::Finished);
            }
        }
        lease = match crate::orm_support::heap_future(|| {
            self.checkpoint_writer.persist_provider_turn(
                &lease,
                &result,
                &scope,
                &correlation_id,
                &route,
                &planned_rules,
                rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
        })
        .await
        {
            Ok(renewed) => renewed,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_checkpoint_uncertain",
                    )
                })
                .await;
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_checkpoint_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        let outcome = match observed {
            AiAgentLoopTurn::Completed => {
                let persisted = match crate::orm_support::heap_future(|| {
                    self.output_writer.persist_output(&lease, &result)
                })
                .await
                {
                    Ok(persisted) => persisted,
                    Err(_) => {
                        if let (Some(service), Some(claim)) = (
                            &self.provider_session_service,
                            result.provider_session_claim(),
                        ) {
                            let _ = service
                                .require_cleanup(claim, "provider_session_output_uncertain")
                                .await;
                        }
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderOutput,
                                "supervised_output_uncertain",
                                result.provider_response_id(),
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                };
                let message_id = persisted.message_id();
                lease = persisted.into_lease();
                if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                    .await?
                    .is_some()
                {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            &result,
                            "provider_session_cancelled_after_output",
                        )
                    })
                    .await;
                    return Ok(SupervisedTurnStep::Finished(
                        AiSupervisedAgentRunOutcome::Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        },
                    ));
                }
                let provider_session_commit = match result.provider_session_commit(message_id) {
                    Ok(Some(commit)) => {
                        let Some(service) = &self.provider_session_service else {
                            crate::orm_support::heap_future(|| {
                                self.invalidate_result_provider_session(
                                    &result,
                                    "provider_session_commit_service_unavailable",
                                )
                            })
                            .await;
                            return (crate::orm_support::heap_future(|| {
                                self.finish_recovery(
                                    &lease,
                                    &guard,
                                    AiAgentRecoveryPhase::ProviderOutput,
                                    "provider_session_commit_service_unavailable",
                                    result.provider_response_id(),
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        };
                        let claim = result.provider_session_claim().ok_or(AiError::Conflict)?;
                        Some((service.clone(), claim.clone(), commit))
                    }
                    Ok(None) => None,
                    Err(_) => {
                        if let (Some(service), Some(claim)) = (
                            &self.provider_session_service,
                            result.provider_session_claim(),
                        ) {
                            let _ = service
                                .require_cleanup(claim, "provider_session_commit_proof_invalid")
                                .await;
                        }
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderOutput,
                                "provider_session_commit_proof_invalid",
                                result.provider_response_id(),
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                };
                let completion = AiRunCompletion::new(
                    AiRunState::Completed,
                    "supervised_agent_completed",
                    None,
                    result.provider_response_id().map(str::to_owned),
                )?;
                if let Err(error) =
                    crate::orm_support::heap_future(|| self.run_control.finish(&lease, completion))
                        .await
                {
                    if let Some((service, claim, _)) = &provider_session_commit {
                        let _ = service
                            .require_cleanup(claim, "provider_session_terminal_write_uncertain")
                            .await;
                    }
                    return Err(error);
                }
                if let Some((service, claim, commit)) = provider_session_commit {
                    if result.is_withheld_native_task_context() {
                        // This tool-free thread is a restricted completed-task projection.
                        // Do not leave its empty offering as the next ordinary run's thread.
                        let _ = service
                            .require_cleanup(&claim, "native_withheld_task_context_completed")
                            .await;
                    } else if service.commit_turn(&lease, &claim, commit).await.is_err() {
                        let _ = service
                            .require_cleanup(&claim, "provider_session_commit_uncertain")
                            .await;
                    }
                }
                Ok(AiSupervisedAgentRunOutcome::Completed {
                    message_id,
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                })
            }
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index,
                call_count,
            } => {
                if call_count != 1 || result.provider_response_id().is_none() {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            &result,
                            "provider_session_tool_batch_unsupported",
                        )
                    })
                    .await;
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(&lease, &guard, "supervised_tool_batch_unsupported")
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
                if !guard.has_provider_turn_capacity() {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            &result,
                            "provider_session_continuation_limit_reached",
                        )
                    })
                    .await;
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(&lease, &guard, "supervised_continuation_limit_reached")
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
                let binding = match plan_binding(&classified_bindings, &result) {
                    Some(binding) => binding,
                    None => {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "provider_session_classified_binding_missing",
                            )
                        })
                        .await;
                        return (crate::orm_support::heap_future(|| {
                            self.finish_failed(
                                &lease,
                                &guard,
                                "classified_mutation_binding_missing",
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                };
                let rules = match crate::orm_support::heap_future(|| {
                    self.rule_resolver.resolve_rules(&lease, &scope)
                })
                .await
                {
                    Ok(current)
                        if current.rules().fingerprint() == planned_rules.fingerprint()
                            && current.rules().constrain_tool(
                                result.tool_calls()[0].tool_fingerprint(),
                                binding.0,
                                binding.1,
                            ) == Some(binding.1) =>
                    {
                        current
                    }
                    _ => {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "provider_session_tool_rule_denied",
                            )
                        })
                        .await;
                        return (crate::orm_support::heap_future(|| {
                            self.finish_failed(&lease, &guard, "supervised_tool_rule_denied")
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                };
                let completed_rule_usage = match rule_usage.accept_tool_calls(1, &rules) {
                    Ok(usage) => usage,
                    Err(_) => {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "provider_session_rule_steps_exceeded",
                            )
                        })
                        .await;
                        return (crate::orm_support::heap_future(|| {
                            self.finish_failed(&lease, &guard, "supervised_rule_steps_exceeded")
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                };
                let context = AiApplicationToolCallContext::new(
                    provider_turn_index,
                    0,
                    scope.clone(),
                    correlation_id.clone(),
                    result.budget_reservation_id().0.to_string(),
                )?;
                if binding
                    == (
                        crate::ToolMaturity::AutonomousWrite,
                        crate::AiApprovalRule::None,
                    )
                {
                    let outcome = match crate::orm_support::heap_future(|| {
                        self.automatic_executor
                            .execute(&lease, &result, context, route.clone())
                    })
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err(_) => {
                            crate::orm_support::heap_future(|| {
                                self.invalidate_result_provider_session(
                                    &result,
                                    "provider_session_automatic_mutation_uncertain",
                                )
                            })
                            .await;
                            return (crate::orm_support::heap_future(|| {
                                self.finish_recovery(
                                    &lease,
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "automatic_mutation_uncertain",
                                    result.provider_response_id(),
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        }
                    };
                    let Some(persisted) = outcome.persisted() else {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "provider_session_automatic_mutation_recovery",
                            )
                        })
                        .await;
                        return Ok(SupervisedTurnStep::Finished(
                            AiSupervisedAgentRunOutcome::RecoveryRequired {
                                phase: AiAgentRecoveryPhase::ApplicationTool,
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            },
                        ));
                    };
                    if guard.observe_tool_result(persisted).is_err() {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "provider_session_automatic_result_invalid",
                            )
                        })
                        .await;
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                persisted.lease(),
                                &guard,
                                AiAgentRecoveryPhase::ApplicationTool,
                                "automatic_mutation_result_invalid",
                                result.provider_response_id(),
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                    if crate::orm_support::heap_future(|| {
                        self.run_control.cancellation(persisted.lease())
                    })
                    .await?
                    .is_some()
                    {
                        crate::orm_support::heap_future(|| {
                            self.invalidate_result_provider_session(
                                &result,
                                "provider_session_automatic_cancelled_after_effect",
                            )
                        })
                        .await;
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                persisted.lease(),
                                &guard,
                                AiAgentRecoveryPhase::ApplicationTool,
                                "automatic_mutation_cancelled_after_effect",
                                result.provider_response_id(),
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                    let continuation = match guard.continuation() {
                        Ok(continuation) => continuation,
                        Err(_) => {
                            crate::orm_support::heap_future(|| {
                                self.invalidate_result_provider_session(
                                    &result,
                                    "provider_session_automatic_continuation_invalid",
                                )
                            })
                            .await;
                            return (crate::orm_support::heap_future(|| {
                                self.finish_recovery(
                                    persisted.lease(),
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "automatic_mutation_continuation_invalid",
                                    result.provider_response_id(),
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        }
                    };
                    lease = match crate::orm_support::heap_future(|| {
                        self.checkpoint_writer.persist_automatic_mutation_batch(
                            persisted.lease(),
                            &result,
                            persisted,
                            &continuation,
                            &scope,
                            &correlation_id,
                            &route,
                            &planned_rules,
                            completed_rule_usage,
                            guard.provider_turns(),
                            guard.total_tool_calls(),
                        )
                    })
                    .await
                    {
                        Ok(renewed) => renewed,
                        Err(_) => {
                            crate::orm_support::heap_future(|| {
                                self.invalidate_result_provider_session(
                                    &result,
                                    "provider_session_automatic_checkpoint_uncertain",
                                )
                            })
                            .await;
                            return (crate::orm_support::heap_future(|| {
                                self.finish_recovery(
                                    persisted.lease(),
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "automatic_mutation_checkpoint_uncertain",
                                    result.provider_response_id(),
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        }
                    };
                    let adopted = match crate::orm_support::heap_future(|| {
                        self.checkpoint_control.adopt_automatic(&lease)
                    })
                    .await
                    {
                        Ok(Some(adopted)) => adopted,
                        Ok(None) | Err(_) => {
                            crate::orm_support::heap_future(|| {
                                self.invalidate_result_provider_session(
                                    &result,
                                    "provider_session_automatic_adoption_failed",
                                )
                            })
                            .await;
                            return (crate::orm_support::heap_future(|| {
                                self.finish_recovery(
                                    &lease,
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "automatic_mutation_checkpoint_adoption_failed",
                                    result.provider_response_id(),
                                )
                            })
                            .await)
                                .map(SupervisedTurnStep::Finished);
                        }
                    };
                    return (crate::orm_support::heap_future(|| {
                        self.continue_from_automatic(lease, adopted)
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
                let expires_at = self
                    .clock
                    .now()
                    .checked_add(self.limits.approval_ttl)
                    .ok_or(AiError::PersistenceFailed)?;
                let wait = match crate::orm_support::heap_future(|| {
                    self.approval_stager.stage(
                        &lease,
                        &result,
                        context,
                        expires_at,
                        self.limits.recent_mfa_required,
                    )
                })
                .await
                {
                    Ok(wait) => wait,
                    Err(_) => {
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ApplicationTool,
                                "supervised_approval_staging_uncertain",
                                result.provider_response_id(),
                            )
                        })
                        .await)
                            .map(SupervisedTurnStep::Finished);
                    }
                };
                if wait.lease().state() != AiRunState::WaitingApproval {
                    return Err(AiError::Conflict);
                }
                Ok(AiSupervisedAgentRunOutcome::WaitingApproval {
                    approval_id: wait.approval_id(),
                    tool_call_id: wait.tool_call_id(),
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                })
            }
        };
        outcome.map(SupervisedTurnStep::Finished)
    }

    async fn replan_unstarted_static_offering_bounded(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        context: &crate::AiUnstartedStaticOfferingReplan,
    ) -> Result<Option<AiSupervisedAgentTurnPlan>, AiError> {
        let remaining = lease.lease_expires_at() - self.clock.now();
        if !remaining.is_positive() {
            return Err(AiError::Conflict);
        }
        let deadline =
            tokio::time::Instant::now() + remaining.min(Duration::seconds(30)).unsigned_abs();
        let operation = async {
            let callback = self.planner.replan_unstarted_static_offering(
                lease,
                provider_turns,
                context.clone(),
            );
            tokio::pin!(callback);
            let replacement = loop {
                tokio::select! {
                    result = &mut callback => break result?,
                    cancellation = self.run_control.wait_for_cancellation(
                        lease, std::time::Duration::from_millis(250),
                    ) => {
                        if cancellation?.is_some()
                            || self.clock.now() >= lease.lease_expires_at()
                        {
                            return Err(AiError::Conflict);
                        }
                    }
                }
            };
            // No renewal occurs while the host plans. A completed callback does not
            // authorize a replacement after cancellation, expiry or changed custody.
            if self.clock.now() >= lease.lease_expires_at()
                || self.run_control.cancellation(lease).await?.is_some()
            {
                return Err(AiError::Conflict);
            }
            context
                .validate_current_unstarted_cleanup(
                    lease,
                    self.provider_session_service
                        .as_deref()
                        .ok_or(AiError::Conflict)?,
                    self.clock.now(),
                )
                .await?;
            Ok(replacement)
        };
        let replacement = tokio::time::timeout_at(deadline, operation)
            .await
            .map_err(|_| AiError::ProviderFailed)??;
        // A non-yielding host callback must also fail the same monotonic bound.
        if tokio::time::Instant::now() >= deadline {
            return Err(AiError::ProviderFailed);
        }
        Ok(replacement)
    }

    async fn execute_provider_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<crate::AiProviderCallResult, SupervisedProviderTurnFailure> {
        let provider_lease = lease.clone();
        let provider = self.provider_executor.execute_turn(&provider_lease, plan);
        tokio::pin!(provider);
        let delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            let heartbeat = tokio::time::sleep(delay);
            tokio::pin!(heartbeat);
            tokio::select! {
                result = &mut provider => {
                    return result.map_err(|error| classify_supervised_turn_failure(&error));
                }
                () = &mut heartbeat => {
                    let (renewal, completed_provider) = crate::provider_calls::maintenance::poll_provider_during_maintenance(provider.as_mut(),self.run_control.heartbeat(lease)).await;
                    *lease = renewal.map_err(SupervisedProviderTurnFailure::LeaseLost)?;
                    if let Some(result) = completed_provider { return result.map_err(|error| classify_supervised_turn_failure(&error)); }
                }
            }
        }
    }

    async fn execute_retained_provider_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        plan: AiProviderCallPlan,
        session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        dynamic: Option<Arc<dyn crate::AiProviderDynamicToolExecution>>,
    ) -> Result<crate::AiProviderCallResult, SupervisedProviderTurnFailure> {
        let lease_state = Arc::new(Mutex::new(lease.clone()));
        let provider = self.provider_executor.execute_retained_turn(
            lease_state.clone(),
            plan,
            session_plan,
            session_service,
            dynamic,
        );
        tokio::pin!(provider);
        let delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            let heartbeat = async {
                tokio::time::sleep(delay).await;
                lease_state.lock().await
            };
            tokio::pin!(heartbeat);
            tokio::select! {
                result = &mut provider => {
                    *lease = lease_state.lock().await.clone();
                    return result.map_err(|error| classify_supervised_turn_failure(&error));
                }
                mut current = &mut heartbeat => {
                    let (renewal, completed_provider) = crate::provider_calls::maintenance::poll_provider_during_maintenance(provider.as_mut(),self.run_control.heartbeat(&current)).await;
                    let renewed = renewal.map_err(SupervisedProviderTurnFailure::LeaseLost)?;
                    *lease = renewed.clone();
                    *current = renewed;
                    drop(current);
                    if let Some(result) = completed_provider { return result.map_err(|error| classify_supervised_turn_failure(&error)); }
                }
            }
        }
    }

    async fn finish_failed(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        code: &str,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let completion =
            AiRunCompletion::new(AiRunState::Failed, code, Some(code.to_owned()), None)?;
        self.run_control.finish(lease, completion).await?;
        Ok(AiSupervisedAgentRunOutcome::Failed {
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }

    async fn finish_recovery(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        phase: AiAgentRecoveryPhase,
        code: &str,
        provider_response_id: Option<&str>,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        self.finish_recovery_counts(
            lease,
            phase,
            code,
            provider_response_id,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
    }

    async fn finish_recovery_counts(
        &self,
        lease: &AiRunLease,
        phase: AiAgentRecoveryPhase,
        code: &str,
        provider_response_id: Option<&str>,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let completion = AiRunCompletion::new(
            AiRunState::RecoveryRequired,
            code,
            Some(code.to_owned()),
            provider_response_id.map(str::to_owned),
        )?;
        self.run_control.finish(lease, completion).await?;
        Ok(AiSupervisedAgentRunOutcome::RecoveryRequired {
            phase,
            provider_turns,
            total_tool_calls,
        })
    }
}

enum SupervisedProviderTurnFailure {
    Provider,
    BudgetDenied,
    PreTransportProvider,
    StatelessNativeItemRejected,
    LeaseLost(AiError),
}

/// Separates proof-bearing refusals from an uncertain turn.
///
/// See the read-only coordinator for the full argument. Budget denial, typed
/// pre-dispatch rejection, and a provider-session cleanup deferral all prove
/// that no business turn crossed the provider boundary.
const fn classify_supervised_turn_failure(error: &AiError) -> SupervisedProviderTurnFailure {
    match error {
        AiError::PreTransportBudgetDenied => SupervisedProviderTurnFailure::BudgetDenied,
        AiError::PreTransportProviderFailed
        | AiError::PreTransportToolSourceUnavailable
        | AiError::ProviderSessionDeferred => SupervisedProviderTurnFailure::PreTransportProvider,
        AiError::StatelessNativeItemRejected => {
            SupervisedProviderTurnFailure::StatelessNativeItemRejected
        }
        _ => SupervisedProviderTurnFailure::Provider,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use agql_auth::{
        AccessTokenMetadata, AuthPrincipal, AuthUser, FixedClock, PrincipalReference,
        SessionContext,
    };
    use serde_json::json;

    use super::*;
    use crate::{
        AiAgentContinuation, AiAgentRuleResolution, AiDataSourceRef, AiDestinationTrust,
        AiEgressCapability, AiEgressManifest, AiPersistedApplicationToolCall,
        AiPersistedProviderOutput, AiRuleApprovalRequirement, AiRuleBudgetCeilings,
        AiRuleConstraints, AiSourceTrust, DataClassification, ModelContinuation, ToolMaturity,
    };

    struct TestRunControl {
        finishes: Mutex<Vec<(AiRunState, String, Option<String>)>>,
    }

    impl TestRunControl {
        fn new() -> Self {
            Self {
                finishes: Mutex::new(Vec::new()),
            }
        }

        fn final_states(&self) -> Vec<AiRunState> {
            self.finishes
                .lock()
                .expect("test finish lock should not be poisoned")
                .iter()
                .map(|(state, _, _)| *state)
                .collect()
        }

        fn final_codes(&self) -> Vec<(String, Option<String>)> {
            self.finishes
                .lock()
                .expect("test finish lock should not be poisoned")
                .iter()
                .map(|(_, outcome, error)| (outcome.clone(), error.clone()))
                .collect()
        }
    }

    #[async_trait]
    impl AiAgentRunControl for TestRunControl {
        async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
            Ok(lease.clone())
        }

        async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
            Ok(lease.clone())
        }

        async fn finish(
            &self,
            _lease: &AiRunLease,
            completion: AiRunCompletion,
        ) -> Result<(), AiError> {
            self.finishes
                .lock()
                .expect("test finish lock should not be poisoned")
                .push((
                    completion.final_state(),
                    completion.outcome_code().to_owned(),
                    completion.test_error_code().map(str::to_owned),
                ));
            Ok(())
        }
    }

    struct TestProviderExecutor {
        responses: Mutex<VecDeque<Result<crate::AiProviderCallResult, AiError>>>,
        require_checkpoint_cleared: bool,
        calls: AtomicUsize,
        closed: Mutex<Vec<(crate::AiProviderRunBinding, crate::AiProviderRunCloseReason)>>,
    }

    impl TestProviderExecutor {
        fn remaining_responses(&self) -> usize {
            self.responses
                .lock()
                .expect("test provider lock should not be poisoned")
                .len()
        }
    }

    #[async_trait]
    impl AiAgentProviderTurnExecutor for TestProviderExecutor {
        async fn close_run(
            &self,
            lease: &AiRunLease,
            reason: crate::AiProviderRunCloseReason,
        ) -> Result<(), AiError> {
            self.closed
                .lock()
                .unwrap()
                .push((crate::AiProviderRunBinding::from_lease(lease)?, reason));
            Ok(())
        }

        async fn execute_turn(
            &self,
            lease: &AiRunLease,
            _plan: AiProviderCallPlan,
        ) -> Result<crate::AiProviderCallResult, AiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.require_checkpoint_cleared && lease.latest_checkpoint_id().is_some() {
                return Err(AiError::Conflict);
            }
            self.responses
                .lock()
                .expect("test provider lock should not be poisoned")
                .pop_front()
                .expect("test provider response should exist")
        }
    }

    struct RetainedSupervisedProviderExecutor {
        result: Mutex<Option<crate::AiProviderCallResult>>,
        claim: crate::AiProviderSessionClaim,
        reclaimed: Arc<AtomicBool>,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl AiAgentProviderTurnExecutor for RetainedSupervisedProviderExecutor {
        async fn execute_turn(
            &self,
            _lease: &AiRunLease,
            _plan: AiProviderCallPlan,
        ) -> Result<crate::AiProviderCallResult, AiError> {
            Err(AiError::Conflict)
        }

        async fn execute_retained_turn(
            &self,
            lease: Arc<tokio::sync::Mutex<AiRunLease>>,
            _plan: AiProviderCallPlan,
            _session_plan: crate::AiProviderSessionTurnPlan,
            _session_service: Arc<dyn crate::AiProviderSessionService>,
            _execution: Option<Arc<dyn crate::AiProviderDynamicToolExecution>>,
        ) -> Result<crate::AiProviderCallResult, AiError> {
            if lease.lock().await.latest_checkpoint_id().is_some()
                || !self.reclaimed.load(Ordering::SeqCst)
            {
                return Err(AiError::Conflict);
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result
                .lock()
                .expect("retained result lock should not be poisoned")
                .take()
                .ok_or(AiError::Conflict)
                .map(|result| result.test_with_provider_session_claim(self.claim.clone()))
        }
    }

    struct RetainedSupervisedSessionService {
        claim: Mutex<Option<crate::AiProviderSessionClaim>>,
        run: Arc<TestRunControl>,
        reclaimed: Arc<AtomicBool>,
        commits: AtomicUsize,
        cleanups: AtomicUsize,
    }

    #[async_trait]
    impl crate::AiProviderSessionService for RetainedSupervisedSessionService {
        async fn inspect_for_run(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Option<crate::AiProviderSessionBindingView>, AiError> {
            Ok(None)
        }

        async fn bind_for_run(
            &self,
            _lease: &AiRunLease,
            _request: crate::AiProviderSessionBindRequest,
        ) -> Result<crate::AiProviderSessionClaim, AiError> {
            Err(AiError::Conflict)
        }

        async fn claim_for_run(
            &self,
            _lease: &AiRunLease,
            _expected: &crate::AiProviderSessionDescriptor,
            _expected_transcript_fingerprint: &str,
        ) -> Result<crate::AiProviderSessionClaim, AiError> {
            Err(AiError::Conflict)
        }

        async fn open_for_run(
            &self,
            _lease: &AiRunLease,
            _claim: &crate::AiProviderSessionClaim,
        ) -> Result<crate::AiOpenedProviderSession, AiError> {
            Err(AiError::Conflict)
        }

        async fn heartbeat(
            &self,
            _lease: &AiRunLease,
            claim: &crate::AiProviderSessionClaim,
        ) -> Result<crate::AiProviderSessionClaim, AiError> {
            Ok(claim.clone())
        }

        async fn reclaim_after_wait(
            &self,
            lease: &AiRunLease,
        ) -> Result<crate::AiProviderSessionClaim, AiError> {
            let claim = self
                .claim
                .lock()
                .expect("retained claim lock should not be poisoned")
                .take()
                .ok_or(AiError::Conflict)?;
            if claim.run_id() != lease.run_id()
                || claim.attempt_id() != lease.attempt_id()
                || claim.run_lease_generation() != lease.lease_generation()
                || lease.latest_checkpoint_id().is_some()
            {
                return Err(AiError::Conflict);
            }
            self.reclaimed.store(true, Ordering::SeqCst);
            Ok(claim)
        }

        async fn commit_turn(
            &self,
            _lease: &AiRunLease,
            claim: &crate::AiProviderSessionClaim,
            commit: crate::AiProviderSessionCommit,
        ) -> Result<crate::AiProviderSessionBindingView, AiError> {
            if self.run.final_states() != [AiRunState::Completed]
                || !self.reclaimed.load(Ordering::SeqCst)
            {
                return Err(AiError::Conflict);
            }
            self.commits.fetch_add(1, Ordering::SeqCst);
            Ok(crate::AiProviderSessionBindingView {
                binding_id: claim.binding_id(),
                session_id: claim.session_id(),
                scope: test_scope(),
                descriptor: claim.descriptor().clone(),
                state: crate::AiProviderSessionState::Active,
                through_message_sequence: commit.through_message_sequence(),
                transcript_fingerprint: commit.transcript_fingerprint().to_owned(),
                provider_expires_at: None,
                idle_expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
                absolute_expires_at: time::OffsetDateTime::now_utc() + Duration::hours(1),
                row_version: 2,
                installed_offering_fingerprint: None,
            })
        }

        async fn require_cleanup(
            &self,
            _claim: &crate::AiProviderSessionClaim,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            self.cleanups.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn claim_cleanup(
            &self,
            _worker_id: &str,
        ) -> Result<Option<crate::AiProviderSessionCleanupClaim>, AiError> {
            Ok(None)
        }

        async fn open_for_cleanup(
            &self,
            _claim: &crate::AiProviderSessionCleanupClaim,
            _policy: &crate::AiContentProtectionPolicy,
        ) -> Result<crate::AiProviderSessionDeletionRequest, AiError> {
            Err(AiError::Conflict)
        }

        async fn complete_cleanup(
            &self,
            _claim: &crate::AiProviderSessionCleanupClaim,
            _proof: crate::AiProviderSessionAbsenceProof,
        ) -> Result<(), AiError> {
            Err(AiError::Conflict)
        }

        async fn schedule_cleanup_retry(
            &self,
            _claim: &crate::AiProviderSessionCleanupClaim,
            _delay: Duration,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            Err(AiError::Conflict)
        }
    }

    struct TestPlanner {
        scope: AiScope,
        route: AiToolResultEgressRoute,
        continuation_count: AtomicUsize,
    }

    struct RetainedSupervisedPlanner {
        scope: AiScope,
        route: AiToolResultEgressRoute,
        provider_session: crate::AiProviderSessionTurnPlan,
        continuation_count: AtomicUsize,
    }

    #[async_trait]
    impl AiSupervisedAgentTurnPlanner for RetainedSupervisedPlanner {
        async fn initial_plan(
            &self,
            lease: &AiRunLease,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            Ok(AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), false),
                self.route.clone(),
                test_rules(self.scope.clone()),
                false,
            )?
            .test_with_provider_session(self.provider_session.clone()))
        }

        async fn continuation_plan(
            &self,
            lease: &AiRunLease,
            _provider_turns: u32,
            _continuation: AiAgentContinuation,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            self.continuation_count.fetch_add(1, Ordering::SeqCst);
            Ok(AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), true),
                self.route.clone(),
                test_rules(self.scope.clone()),
                false,
            )?
            .test_with_provider_session(self.provider_session.clone()))
        }
    }

    #[async_trait]
    impl AiSupervisedAgentTurnPlanner for TestPlanner {
        async fn initial_plan(
            &self,
            lease: &AiRunLease,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), false),
                self.route.clone(),
                test_rules(self.scope.clone()),
                false,
            )
        }

        async fn continuation_plan(
            &self,
            lease: &AiRunLease,
            _provider_turns: u32,
            _continuation: AiAgentContinuation,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            self.continuation_count.fetch_add(1, Ordering::SeqCst);
            AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_supervised_plan(lease, self.scope.clone(), true),
                self.route.clone(),
                test_rules(self.scope.clone()),
                false,
            )
        }
    }

    struct TestOutputWriter;

    #[async_trait]
    impl AiAgentProviderOutputWriter for TestOutputWriter {
        async fn persist_output(
            &self,
            lease: &AiRunLease,
            _result: &crate::AiProviderCallResult,
        ) -> Result<AiPersistedProviderOutput, AiError> {
            Ok(AiPersistedProviderOutput::test_output(lease.clone()))
        }
    }

    struct TestCheckpointWriter {
        provider_checkpoints: AtomicUsize,
    }

    #[async_trait]
    impl AiAgentCheckpointWriter for TestCheckpointWriter {
        async fn persist_provider_turn(
            &self,
            lease: &AiRunLease,
            result: &crate::AiProviderCallResult,
            _scope: &AiScope,
            _correlation_id: &str,
            _route: &AiToolResultEgressRoute,
            _rules: &AiResolvedRuleSet,
            _rule_usage: AiRuleRunUsage,
            provider_turns: u32,
            _total_tool_calls: u32,
        ) -> Result<AiRunLease, AiError> {
            if provider_turns == 0 || result.run_id() != lease.run_id() {
                return Err(AiError::Conflict);
            }
            self.provider_checkpoints.fetch_add(1, Ordering::SeqCst);
            Ok(lease.test_with_checkpoint(Uuid::new_v4()))
        }

        async fn persist_tool_batch(
            &self,
            _lease: &AiRunLease,
            _result: &crate::AiProviderCallResult,
            _completed_tools: &[AiPersistedApplicationToolCall],
            _continuation: &AiAgentContinuation,
            _scope: &AiScope,
            _correlation_id: &str,
            _route: &AiToolResultEgressRoute,
            _rules: &AiResolvedRuleSet,
            _rule_usage: AiRuleRunUsage,
            _provider_turns: u32,
            _total_tool_calls: u32,
        ) -> Result<AiRunLease, AiError> {
            Err(AiError::Conflict)
        }
    }

    struct TestCheckpointControl {
        adopted: Mutex<Option<AiAdoptedSupervisedToolBatch>>,
        consumed: AtomicBool,
    }

    #[async_trait]
    impl AiAgentSupervisedCheckpointControl for TestCheckpointControl {
        async fn admit_subscription_results(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
            Ok(Vec::new())
        }

        async fn subscription_adoption_egress_denied_closed(
            &self,
            _lease: &AiRunLease,
        ) -> Result<bool, AiError> {
            Ok(false)
        }

        async fn adopt(
            &self,
            lease: &AiRunLease,
        ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
            let adopted = self
                .adopted
                .lock()
                .expect("test adoption lock should not be poisoned")
                .take();
            if adopted
                .as_ref()
                .map(AiAdoptedSupervisedToolBatch::checkpoint_id)
                != lease.latest_checkpoint_id()
            {
                return Err(AiError::Conflict);
            }
            Ok(adopted)
        }

        async fn consume(
            &self,
            lease: &AiRunLease,
            adopted: &AiAdoptedSupervisedToolBatch,
        ) -> Result<AiRunLease, AiError> {
            if lease.latest_checkpoint_id() != Some(adopted.checkpoint_id())
                || self.consumed.swap(true, Ordering::SeqCst)
            {
                return Err(AiError::Conflict);
            }
            Ok(lease.test_without_checkpoint())
        }
    }

    struct TestSubscriptionCheckpointControl {
        adopted: Mutex<Option<crate::AiAdoptedReadOnlyToolBatch>>,
        consumed: AtomicBool,
    }

    #[async_trait]
    impl AiAgentSupervisedCheckpointControl for TestSubscriptionCheckpointControl {
        async fn admit_subscription_results(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
            Ok(Vec::new())
        }

        async fn subscription_adoption_egress_denied_closed(
            &self,
            _lease: &AiRunLease,
        ) -> Result<bool, AiError> {
            Ok(false)
        }

        async fn adopt(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
            Ok(None)
        }

        async fn consume(
            &self,
            _lease: &AiRunLease,
            _adopted: &AiAdoptedSupervisedToolBatch,
        ) -> Result<AiRunLease, AiError> {
            Err(AiError::Conflict)
        }

        async fn adopt_subscription(
            &self,
            lease: &AiRunLease,
        ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
            let adopted = self
                .adopted
                .lock()
                .expect("test subscription adoption lock should not be poisoned")
                .take();
            if adopted
                .as_ref()
                .map(crate::AiAdoptedReadOnlyToolBatch::checkpoint_id)
                != lease.latest_checkpoint_id()
            {
                return Err(AiError::Conflict);
            }
            Ok(adopted)
        }

        async fn consume_subscription(
            &self,
            lease: &AiRunLease,
            adopted: &crate::AiAdoptedReadOnlyToolBatch,
        ) -> Result<AiRunLease, AiError> {
            if lease.latest_checkpoint_id() != Some(adopted.checkpoint_id())
                || self.consumed.swap(true, Ordering::SeqCst)
            {
                return Err(AiError::Conflict);
            }
            Ok(lease.test_without_checkpoint())
        }
    }

    struct TestApprovalStager {
        calls: AtomicUsize,
        saw_checkpoint: AtomicBool,
    }

    struct TestAutomaticExecutor;

    #[async_trait]
    impl AiAgentAutomaticMutationExecutor for TestAutomaticExecutor {
        async fn execute(
            &self,
            _lease: &AiRunLease,
            _result: &crate::AiProviderCallResult,
            _context: AiApplicationToolCallContext,
            _route: AiToolResultEgressRoute,
        ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
            Err(AiError::Conflict)
        }
    }

    fn unused_automatic() -> Arc<TestAutomaticExecutor> {
        Arc::new(TestAutomaticExecutor)
    }

    struct TestSuccessfulAutomaticExecutor {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl AiAgentAutomaticMutationExecutor for TestSuccessfulAutomaticExecutor {
        async fn execute(
            &self,
            lease: &AiRunLease,
            result: &crate::AiProviderCallResult,
            _context: AiApplicationToolCallContext,
            _route: AiToolResultEgressRoute,
        ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let call = result.tool_calls().first().ok_or(AiError::Conflict)?;
            Ok(crate::AiConsequentialToolCallOutcome::Persisted(Box::new(
                AiPersistedApplicationToolCall::test_completed(
                    lease.clone(),
                    call.call_id(),
                    call.tool_id().as_str(),
                    Some(json!({"updated": true})),
                    Some(test_manifest(lease)),
                ),
            )))
        }
    }

    struct TestAutomaticCheckpointWriter {
        provider_checkpoints: AtomicUsize,
        automatic_checkpoints: AtomicUsize,
    }

    #[async_trait]
    impl AiAgentCheckpointWriter for TestAutomaticCheckpointWriter {
        async fn persist_provider_turn(
            &self,
            lease: &AiRunLease,
            _result: &crate::AiProviderCallResult,
            _scope: &AiScope,
            _correlation_id: &str,
            _route: &AiToolResultEgressRoute,
            _rules: &AiResolvedRuleSet,
            _rule_usage: AiRuleRunUsage,
            _provider_turns: u32,
            _total_tool_calls: u32,
        ) -> Result<AiRunLease, AiError> {
            self.provider_checkpoints.fetch_add(1, Ordering::SeqCst);
            Ok(lease.test_with_checkpoint(Uuid::new_v4()))
        }

        async fn persist_tool_batch(
            &self,
            _lease: &AiRunLease,
            _result: &crate::AiProviderCallResult,
            _completed_tools: &[AiPersistedApplicationToolCall],
            _continuation: &AiAgentContinuation,
            _scope: &AiScope,
            _correlation_id: &str,
            _route: &AiToolResultEgressRoute,
            _rules: &AiResolvedRuleSet,
            _rule_usage: AiRuleRunUsage,
            _provider_turns: u32,
            _total_tool_calls: u32,
        ) -> Result<AiRunLease, AiError> {
            Err(AiError::Conflict)
        }

        async fn persist_automatic_mutation_batch(
            &self,
            lease: &AiRunLease,
            result: &crate::AiProviderCallResult,
            completed_tool: &AiPersistedApplicationToolCall,
            _continuation: &AiAgentContinuation,
            _scope: &AiScope,
            _correlation_id: &str,
            _route: &AiToolResultEgressRoute,
            _rules: &AiResolvedRuleSet,
            _rule_usage: AiRuleRunUsage,
            _provider_turns: u32,
            _total_tool_calls: u32,
        ) -> Result<AiRunLease, AiError> {
            if result.tool_calls().len() != 1
                || completed_tool.provider_call_id() != result.tool_calls()[0].call_id()
            {
                return Err(AiError::Conflict);
            }
            self.automatic_checkpoints.fetch_add(1, Ordering::SeqCst);
            Ok(lease.test_with_checkpoint(Uuid::new_v4()))
        }
    }

    struct TestAutomaticCheckpointControl {
        consumed: AtomicBool,
    }

    #[async_trait]
    impl AiAgentSupervisedCheckpointControl for TestAutomaticCheckpointControl {
        async fn admit_subscription_results(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
            Ok(Vec::new())
        }

        async fn subscription_adoption_egress_denied_closed(
            &self,
            _lease: &AiRunLease,
        ) -> Result<bool, AiError> {
            Ok(false)
        }

        async fn adopt(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
            Ok(None)
        }

        async fn consume(
            &self,
            _lease: &AiRunLease,
            _adopted: &AiAdoptedSupervisedToolBatch,
        ) -> Result<AiRunLease, AiError> {
            Err(AiError::Conflict)
        }

        async fn adopt_automatic(
            &self,
            lease: &AiRunLease,
        ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
            let checkpoint_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
            let result = crate::AiProviderCallResult::test_result(
                lease,
                None,
                "automatic-response",
                vec![("automatic-call", "test.write", json!({"value": 7}))],
            );
            let usage = AiRuleRunUsage::default()
                .accept_provider_with_web_searches(
                    result.usage(),
                    0,
                    &AiAgentRuleResolution::new(
                        test_rules(test_scope()),
                        time::OffsetDateTime::now_utc(),
                    )?,
                )
                .and_then(|usage| {
                    usage.accept_tool_calls(
                        1,
                        &AiAgentRuleResolution::new(
                            test_rules(test_scope()),
                            time::OffsetDateTime::now_utc(),
                        )?,
                    )
                })?;
            let completed = AiPersistedApplicationToolCall::test_completed(
                lease.clone(),
                "automatic-call",
                "test.write",
                Some(json!({"updated": true})),
                Some(test_manifest(lease)),
            );
            let continuation = AiAgentContinuation::from_persisted_results(
                ModelContinuation::ProviderResponse {
                    response_id: "automatic-response".to_owned(),
                },
                crate::ModelReasoningEffort::Unspecified,
                &[completed],
                Vec::new(),
            )?;
            Ok(Some(AiAdoptedAutomaticMutationBatch::new(
                crate::AiAdoptedReadOnlyToolBatch::new(
                    checkpoint_id,
                    1,
                    1,
                    test_scope(),
                    continuation,
                    test_rules(test_scope()).fingerprint().to_owned(),
                    usage,
                ),
            )))
        }

        async fn consume_automatic(
            &self,
            lease: &AiRunLease,
            adopted: &AiAdoptedAutomaticMutationBatch,
        ) -> Result<AiRunLease, AiError> {
            if lease.latest_checkpoint_id() != Some(adopted.checkpoint_id())
                || self.consumed.swap(true, Ordering::SeqCst)
            {
                return Err(AiError::Conflict);
            }
            Ok(lease.test_without_checkpoint())
        }
    }

    struct TestAutomaticPlanner {
        scope: AiScope,
        route: AiToolResultEgressRoute,
        continuation_count: AtomicUsize,
    }

    #[async_trait]
    impl AiSupervisedAgentTurnPlanner for TestAutomaticPlanner {
        async fn initial_plan(
            &self,
            lease: &AiRunLease,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_automatic_mutation_plan(lease, self.scope.clone(), false),
                self.route.clone(),
                test_rules(self.scope.clone()),
                false,
            )
        }

        async fn continuation_plan(
            &self,
            lease: &AiRunLease,
            _provider_turns: u32,
            _continuation: AiAgentContinuation,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            self.continuation_count.fetch_add(1, Ordering::SeqCst);
            AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_automatic_mutation_plan(lease, self.scope.clone(), true),
                self.route.clone(),
                test_rules(self.scope.clone()),
                false,
            )
        }
    }

    #[async_trait]
    impl AiAgentSupervisedApprovalStager for TestApprovalStager {
        async fn stage(
            &self,
            lease: &AiRunLease,
            result: &crate::AiProviderCallResult,
            _context: AiApplicationToolCallContext,
            _expires_at: time::OffsetDateTime,
            _recent_mfa_required: bool,
        ) -> Result<AiSupervisedApprovalWait, AiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if lease.latest_checkpoint_id().is_none() || result.tool_calls().len() != 1 {
                return Err(AiError::Conflict);
            }
            self.saw_checkpoint.store(true, Ordering::SeqCst);
            Ok(AiSupervisedApprovalWait {
                approval_id: AiApprovalId::new(),
                tool_call_id: AiToolCallId::new(),
                lease: lease.test_with_state(AiRunState::WaitingApproval),
            })
        }
    }

    struct TestResumeExecutor {
        outcome: Mutex<Option<AiSupervisedResumeOutcome>>,
    }

    #[async_trait]
    impl AiAgentSupervisedResumeExecutor for TestResumeExecutor {
        async fn resume(
            &self,
            _claim: &crate::AiApprovedRunClaim,
        ) -> Result<AiSupervisedResumeOutcome, AiError> {
            self.outcome
                .lock()
                .expect("test resume lock should not be poisoned")
                .take()
                .ok_or(AiError::Conflict)
        }
    }

    struct TestRuleResolver;

    #[async_trait]
    impl AiAgentRuleResolver for TestRuleResolver {
        async fn resolve_rules(
            &self,
            _lease: &AiRunLease,
            scope: &AiScope,
        ) -> Result<AiAgentRuleResolution, AiError> {
            AiAgentRuleResolution::new(test_rules(scope.clone()), time::OffsetDateTime::now_utc())
        }
    }

    struct ChangingRuleResolver(AtomicUsize);

    #[async_trait]
    impl AiAgentRuleResolver for ChangingRuleResolver {
        async fn resolve_rules(
            &self,
            _lease: &AiRunLease,
            scope: &AiScope,
        ) -> Result<AiAgentRuleResolution, AiError> {
            let call = self.0.fetch_add(1, Ordering::SeqCst);
            AiAgentRuleResolution::new(
                test_rules_with_fingerprint(scope.clone(), if call == 0 { '1' } else { '4' }),
                time::OffsetDateTime::now_utc(),
            )
        }
    }

    fn principal_reference() -> PrincipalReference {
        AuthPrincipal::from(
            AuthUser::new("supervised-coordinator-user".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    tenant_id: Some("supervised-coordinator-tenant".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        )
        .reference()
    }

    fn test_scope() -> AiScope {
        AiScope::new("test", "supervised-coordinator-scope")
            .with_tenant_id("supervised-coordinator-tenant")
    }

    fn test_rules(scope: AiScope) -> AiResolvedRuleSet {
        test_rules_with_fingerprint(scope, '1')
    }

    fn test_rules_with_fingerprint(scope: AiScope, fingerprint: char) -> AiResolvedRuleSet {
        let applied_layers = vec![crate::AiAppliedRuleLayer {
            scope: scope.clone(),
            row_version: i64::from(
                fingerprint
                    .to_digit(16)
                    .expect("test fingerprint marker should be hexadecimal"),
            ),
        }];
        AiResolvedRuleSet::new(
            scope,
            AiRuleConstraints {
                enabled: true,
                maximum_classification: DataClassification::Restricted,
                maximum_tool_maturity: ToolMaturity::AutonomousWrite,
                approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
                allowed_tool_fingerprints: None,
                allowed_provider_kinds: None,
                allowed_provider_capabilities: None,
                allow_provider_retention: true,
                allow_byok: true,
                budget: AiRuleBudgetCeilings {
                    maximum_steps: Some(16),
                    maximum_duration_seconds: Some(3_600),
                    maximum_output_tokens: Some(16_000),
                    maximum_cost_microunits: Some(10_000_000),
                    maximum_provider_calls: Some(8),
                    maximum_tool_units: Some(100),
                    maximum_web_search_calls: Some(4),
                    maximum_image_units: Some(100),
                },
            },
            applied_layers,
        )
        .expect("test rules should validate")
    }

    fn test_route() -> AiToolResultEgressRoute {
        AiToolResultEgressRoute::new(
            "test-provider-profile",
            "test-provider-boundary",
            AiDestinationTrust::ExternalProcessor,
            "supervised-agent-test",
            "none",
            "egress-v1",
        )
        .expect("test route should validate")
    }

    fn retained_descriptor() -> crate::AiProviderSessionDescriptor {
        crate::AiProviderSessionDescriptor::new(
            crate::ProviderKind::OpenAi,
            "coordinator-test-profile",
            "coordinator-test-model",
            "a".repeat(64),
            "test-provider-retained/v1",
            "b".repeat(64),
        )
        .expect("retained test descriptor should validate")
    }

    fn retained_claim(
        lease: &AiRunLease,
        descriptor: crate::AiProviderSessionDescriptor,
    ) -> crate::AiProviderSessionClaim {
        crate::AiProviderSessionClaim {
            binding_id: Uuid::new_v4(),
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            run_lease_generation: lease.lease_generation(),
            binding_claim_generation: 1,
            binding_row_version: 1,
            claim_expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
            through_message_sequence: 0,
            transcript_fingerprint: "c".repeat(64),
            principal_reference: lease.principal_reference().clone(),
            descriptor,
        }
    }

    fn test_manifest(lease: &AiRunLease) -> AiEgressManifest {
        AiEgressManifest {
            provider_profile_id: "test-provider-profile".to_owned(),
            provider_kind: "openai".to_owned(),
            model: "coordinator-test-model".to_owned(),
            destination: "test-provider-boundary".to_owned(),
            destination_trust: AiDestinationTrust::ExternalProcessor,
            capability: AiEgressCapability::ToolResult,
            scope: test_scope(),
            session_id: Some(lease.session_id()),
            run_id: Some(lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: Uuid::new_v4().to_string(),
                classification: DataClassification::Public,
                trust: AiSourceTrust::ResolverResult,
            }],
            estimated_bytes: 64,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: "supervised-agent-test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "egress-v1".to_owned(),
            consent_reference: None,
        }
    }

    fn adopted_checkpoint(lease: &AiRunLease, checkpoint_id: Uuid) -> AiAdoptedSupervisedToolBatch {
        let old_result = crate::AiProviderCallResult::test_result(
            lease,
            None,
            "test-previous-response",
            vec![("test-call", "test.write", json!({"value": "approved"}))],
        );
        let resolution =
            AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
                .expect("test rules should resolve");
        let usage = AiRuleRunUsage::default()
            .accept_provider_with_web_searches(old_result.usage(), 0, &resolution)
            .and_then(|usage| usage.accept_tool_calls(1, &resolution))
            .expect("adopted usage should fit test rules");
        let completed = AiPersistedApplicationToolCall::test_completed(
            lease.clone(),
            "test-call",
            "test.write",
            Some(json!({"updated": true})),
            Some(test_manifest(lease)),
        );
        let continuation = AiAgentContinuation::from_persisted_results(
            ModelContinuation::ProviderResponse {
                response_id: "test-previous-response".to_owned(),
            },
            crate::ModelReasoningEffort::Unspecified,
            &[completed],
            Vec::new(),
        )
        .expect("test continuation should bind");
        AiAdoptedSupervisedToolBatch::test_adopted(
            checkpoint_id,
            1,
            1,
            test_scope(),
            continuation,
            resolution.rules().fingerprint().to_owned(),
            usage,
        )
    }

    fn adopted_subscription_checkpoint(
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> crate::AiAdoptedReadOnlyToolBatch {
        let old_result = crate::AiProviderCallResult::test_result(
            lease,
            None,
            "test-previous-response",
            vec![(
                "subscription-call",
                "test.subscription",
                json!({"maximumEvents": 1}),
            )],
        );
        let resolution =
            AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
                .expect("test rules should resolve");
        let usage = AiRuleRunUsage::default()
            .accept_provider_with_web_searches(old_result.usage(), 0, &resolution)
            .and_then(|usage| usage.accept_tool_calls(1, &resolution))
            .expect("subscription usage should fit test rules");
        let completed = AiPersistedApplicationToolCall::test_completed(
            lease.clone(),
            "subscription-call",
            "test.subscription",
            Some(json!({"event": {"id": "wanted"}})),
            Some(test_manifest(lease)),
        );
        let continuation = AiAgentContinuation::from_persisted_results(
            ModelContinuation::ProviderResponse {
                response_id: "test-previous-response".to_owned(),
            },
            crate::ModelReasoningEffort::Unspecified,
            &[completed],
            Vec::new(),
        )
        .expect("subscription continuation should bind");
        crate::AiAdoptedReadOnlyToolBatch::new(
            checkpoint_id,
            1,
            1,
            test_scope(),
            continuation,
            resolution.rules().fingerprint().to_owned(),
            usage,
        )
    }

    fn limits() -> AiSupervisedAgentCoordinatorLimits {
        limits_with_provider_turns(4)
    }

    fn limits_with_provider_turns(
        maximum_provider_turns: u32,
    ) -> AiSupervisedAgentCoordinatorLimits {
        AiSupervisedAgentCoordinatorLimits::new(
            AiAgentLoopLimits::new(maximum_provider_turns, 8)
                .expect("test loop limits should validate"),
            Duration::milliseconds(50),
            Duration::minutes(10),
            true,
        )
        .expect("test supervised limits should validate")
    }

    fn unused_resume() -> Arc<TestResumeExecutor> {
        Arc::new(TestResumeExecutor {
            outcome: Mutex::new(Some(AiSupervisedResumeOutcome::RecoveryRequired {
                tool_call_id: AiToolCallId::new(),
                provider_turns: 0,
                total_tool_calls: 0,
            })),
        })
    }

    #[tokio::test]
    async fn approved_retained_continuation_reclaims_then_commits_terminal_turn() {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let control = Arc::new(TestCheckpointControl {
            adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        });
        let descriptor = retained_descriptor();
        let claim = retained_claim(&claimed, descriptor.clone());
        let reclaimed = Arc::new(AtomicBool::new(false));
        let provider = Arc::new(RetainedSupervisedProviderExecutor {
            result: Mutex::new(Some(crate::AiProviderCallResult::test_result(
                &claimed,
                Some("test-previous-response".to_owned()),
                "supervised-retained-final",
                Vec::new(),
            ))),
            claim: claim.clone(),
            reclaimed: reclaimed.clone(),
            calls: AtomicUsize::new(0),
        });
        let run = Arc::new(TestRunControl::new());
        let sessions = Arc::new(RetainedSupervisedSessionService {
            claim: Mutex::new(Some(claim)),
            run: run.clone(),
            reclaimed,
            commits: AtomicUsize::new(0),
            cleanups: AtomicUsize::new(0),
        });
        let planner = Arc::new(RetainedSupervisedPlanner {
            scope: test_scope(),
            route: test_route(),
            provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
                .expect("retained plan should validate"),
            continuation_count: AtomicUsize::new(0),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            control.clone(),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            planner.clone(),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        )
        .with_provider_session_service(sessions.clone());

        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("retained supervised continuation should complete");

        assert!(
            matches!(
                outcome,
                AiSupervisedAgentRunOutcome::Completed {
                    provider_turns: 2,
                    total_tool_calls: 1,
                    ..
                }
            ),
            "unexpected outcome: {outcome:?}; provider calls {}; reclaimed {}; final states {:?}",
            provider.calls.load(Ordering::SeqCst),
            sessions.reclaimed.load(Ordering::SeqCst),
            run.final_states(),
        );
        assert!(control.consumed.load(Ordering::SeqCst));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
        assert_eq!(sessions.commits.load(Ordering::SeqCst), 1);
        assert_eq!(sessions.cleanups.load(Ordering::SeqCst), 0);
        assert_eq!(run.final_states(), vec![AiRunState::Completed]);
    }

    #[tokio::test]
    async fn automatic_mutation_checkpoints_once_and_continues_to_final_output() {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([
                Ok(crate::AiProviderCallResult::test_result(
                    &lease,
                    None,
                    "automatic-response",
                    vec![("automatic-call", "test.write", json!({"value": 7}))],
                )),
                Ok(crate::AiProviderCallResult::test_result(
                    &lease,
                    Some("automatic-response".to_owned()),
                    "automatic-completed-response",
                    Vec::new(),
                )),
            ])),
            require_checkpoint_cleared: true,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let checkpoints = Arc::new(TestAutomaticCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
            automatic_checkpoints: AtomicUsize::new(0),
        });
        let automatic = Arc::new(TestSuccessfulAutomaticExecutor {
            calls: AtomicUsize::new(0),
        });
        let planner = Arc::new(TestAutomaticPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        });
        let planned = planner
            .initial_plan(&lease)
            .await
            .expect("automatic initial plan should validate");
        let resolution =
            AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
                .expect("automatic test rules should resolve");
        planned
            .provider_call
            .project_supervised_rule_usage(&resolution, AiRuleRunUsage::default(), false)
            .expect("automatic initial plan should satisfy rules");
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            checkpoints.clone(),
            Arc::new(TestAutomaticCheckpointControl {
                consumed: AtomicBool::new(false),
            }),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            automatic.clone(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            planner.clone(),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("automatic mutation should continue to final output");

        assert!(matches!(
            outcome,
            AiSupervisedAgentRunOutcome::Completed {
                provider_turns: 2,
                total_tool_calls: 1,
                ..
            }
        ));
        assert_eq!(automatic.calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        assert_eq!(checkpoints.provider_checkpoints.load(Ordering::SeqCst), 2);
        assert_eq!(checkpoints.automatic_checkpoints.load(Ordering::SeqCst), 1);
        assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![(
                crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
                crate::AiProviderRunCloseReason::Completed
            )]
        );
        assert_eq!(run.final_states(), vec![AiRunState::Completed]);
    }

    #[derive(Default)]
    struct NativeHeartbeatGate {
        writer: tokio::sync::Mutex<()>,
        started: tokio::sync::Notify,
        finished: AtomicBool,
    }

    struct NativeHeartbeatRun(Arc<NativeHeartbeatGate>);
    #[async_trait]
    impl AiAgentRunControl for NativeHeartbeatRun {
        async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
            Ok(lease.clone())
        }
        async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
            self.0.started.notify_one();
            let _writer = self.0.writer.lock().await;
            tokio::task::yield_now().await;
            self.0.finished.store(true, Ordering::SeqCst);
            Ok(lease.clone())
        }
        async fn finish(&self, _: &AiRunLease, _: AiRunCompletion) -> Result<(), AiError> {
            Ok(())
        }
    }
    struct NativeHeartbeatProvider(Arc<NativeHeartbeatGate>);
    impl NativeHeartbeatProvider {
        async fn complete(
            &self,
            lease: &AiRunLease,
        ) -> Result<crate::AiProviderCallResult, AiError> {
            let writer = self.0.writer.lock().await;
            self.0.started.notified().await;
            drop(writer);
            Ok(crate::AiProviderCallResult::test_result(
                lease,
                None,
                "native-heartbeat",
                vec![],
            ))
        }
    }
    #[async_trait]
    impl AiAgentProviderTurnExecutor for NativeHeartbeatProvider {
        async fn execute_turn(
            &self,
            lease: &AiRunLease,
            _: AiProviderCallPlan,
        ) -> Result<crate::AiProviderCallResult, AiError> {
            self.complete(lease).await
        }
        async fn execute_retained_turn(
            &self,
            lease: Arc<tokio::sync::Mutex<AiRunLease>>,
            _: AiProviderCallPlan,
            _: crate::AiProviderSessionTurnPlan,
            _: Arc<dyn crate::AiProviderSessionService>,
            _: Option<Arc<dyn crate::AiProviderDynamicToolExecution>>,
        ) -> Result<crate::AiProviderCallResult, AiError> {
            let held = lease.lock().await;
            // Simulate a callback that needs continued polling while the heartbeat waits for its fence.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            let snapshot = held.clone();
            drop(held);
            self.complete(&snapshot).await
        }
    }

    async fn native_heartbeat_case(retained: bool) {
        let gate = Arc::new(NativeHeartbeatGate::default());
        let mut lease = AiRunLease::test_running(principal_reference());
        let mut limits = limits();
        limits.heartbeat_interval = Duration::milliseconds(1);
        let coordinator = AiSupervisedAgentCoordinator::new(
            Arc::new(NativeHeartbeatRun(gate.clone())),
            Arc::new(NativeHeartbeatProvider(gate.clone())),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits,
        );
        let plan = AiProviderCallPlan::test_supervised_plan(&lease, test_scope(), false);
        let work = async {
            if retained {
                let descriptor = retained_descriptor();
                let sessions = Arc::new(RetainedSupervisedSessionService {
                    claim: Mutex::new(None),
                    run: Arc::new(TestRunControl::new()),
                    reclaimed: Arc::new(AtomicBool::new(false)),
                    commits: AtomicUsize::new(0),
                    cleanups: AtomicUsize::new(0),
                });
                coordinator
                    .execute_retained_provider_with_heartbeats(
                        &mut lease,
                        plan,
                        crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64)).unwrap(),
                        sessions,
                        None,
                    )
                    .await
            } else {
                coordinator
                    .execute_provider_with_heartbeats(&mut lease, plan)
                    .await
            }
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), work)
                .await
                .expect("provider-held write must make progress while renewal waits")
                .is_ok()
        );
        assert!(
            gate.finished.load(Ordering::SeqCst),
            "started renewal must settle before returning provider completion"
        );
    }
    #[tokio::test]
    async fn native_supervised_heartbeat_polls_writer_and_drains_renewal() {
        native_heartbeat_case(false).await;
    }
    #[tokio::test]
    async fn native_retained_heartbeat_polls_callback_fence_then_writer_and_drains_renewal() {
        native_heartbeat_case(true).await;
    }

    #[tokio::test]
    async fn pre_transport_budget_denial_is_a_certain_supervised_failure() {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Err(AiError::PreTransportBudgetDenied)])),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("a supervised budget denial is a clean terminal failure");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 0,
                total_tool_calls: 0,
            }
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider.remaining_responses(), 0);
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![(
                crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
                crate::AiProviderRunCloseReason::Failed
            )]
        );
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
        assert_eq!(
            crate::classify_run_retry(
                crate::AiRunRetryEvidence {
                    terminal: crate::AiRunTerminalEvent::Failed,
                    produced_assistant_output: false,
                    provider_dispatch_possible: false,
                    consequential_tool_dispatch_possible: false,
                },
                Some("provider_budget_denied"),
            ),
            crate::AiRunRetryAdmission::Allowed
        );
    }

    #[tokio::test]
    async fn pre_transport_provider_rejection_is_a_certain_supervised_failure() {
        for error in [
            AiError::PreTransportProviderFailed,
            AiError::PreTransportToolSourceUnavailable,
        ] {
            let lease = AiRunLease::test_running(principal_reference());
            let run = Arc::new(TestRunControl::new());
            let provider = Arc::new(TestProviderExecutor {
                responses: Mutex::new(VecDeque::from([Err(error)])),
                require_checkpoint_cleared: false,
                calls: AtomicUsize::new(0),
                closed: Mutex::new(Vec::new()),
            });
            let coordinator = AiSupervisedAgentCoordinator::new(
                run.clone(),
                provider.clone(),
                Arc::new(TestOutputWriter),
                Arc::new(TestCheckpointWriter {
                    provider_checkpoints: AtomicUsize::new(0),
                }),
                Arc::new(TestCheckpointControl {
                    adopted: Mutex::new(None),
                    consumed: AtomicBool::new(false),
                }),
                Arc::new(TestApprovalStager {
                    calls: AtomicUsize::new(0),
                    saw_checkpoint: AtomicBool::new(false),
                }),
                unused_automatic(),
                unused_resume(),
                Arc::new(TestRuleResolver),
                Arc::new(TestPlanner {
                    scope: test_scope(),
                    route: test_route(),
                    continuation_count: AtomicUsize::new(0),
                }),
                Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
                limits(),
            );

            let outcome = coordinator
                .execute_claimed(&lease)
                .await
                .expect("a proven supervised pre-transport rejection should fail cleanly");

            assert_eq!(
                outcome,
                AiSupervisedAgentRunOutcome::Failed {
                    provider_turns: 0,
                    total_tool_calls: 0,
                }
            );
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            assert_eq!(provider.remaining_responses(), 0);
            assert_eq!(
                *provider.closed.lock().unwrap(),
                vec![(
                    crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
                    crate::AiProviderRunCloseReason::Failed
                )]
            );
            assert_eq!(run.final_states(), vec![AiRunState::Failed]);
            assert_eq!(
                crate::classify_run_retry(
                    crate::AiRunRetryEvidence {
                        terminal: crate::AiRunTerminalEvent::Failed,
                        produced_assistant_output: false,
                        provider_dispatch_possible: false,
                        consequential_tool_dispatch_possible: false,
                    },
                    Some("provider_pre_transport_failed"),
                ),
                crate::AiRunRetryAdmission::Allowed
            );
        }
    }

    #[test]
    fn retained_cleanup_deferral_keeps_the_supervised_turn_out_of_recovery() {
        assert!(matches!(
            classify_supervised_turn_failure(&AiError::ProviderSessionDeferred),
            SupervisedProviderTurnFailure::PreTransportProvider
        ));
    }

    #[tokio::test]
    async fn provider_turn_is_checkpointed_before_one_approval_is_staged() {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &lease,
                    None,
                    "supervised-response",
                    vec![("write-call", "test.write", json!({"value": 7}))],
                ),
            )])),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let checkpoints = Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        });
        let stager = Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            checkpoints.clone(),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            stager.clone(),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("supervised turn should wait for approval");

        assert!(matches!(
            outcome,
            AiSupervisedAgentRunOutcome::WaitingApproval {
                provider_turns: 1,
                total_tool_calls: 1,
                ..
            }
        ));
        assert_eq!(checkpoints.provider_checkpoints.load(Ordering::SeqCst), 1);
        assert_eq!(stager.calls.load(Ordering::SeqCst), 1);
        assert!(stager.saw_checkpoint.load(Ordering::SeqCst));
        assert!(run.final_states().is_empty());
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![(
                crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
                crate::AiProviderRunCloseReason::Parked
            )]
        );
    }

    #[tokio::test]
    async fn parallel_supervised_calls_fail_without_staging_any_approval() {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &lease,
                    None,
                    "parallel-response",
                    vec![
                        ("write-call-1", "test.write", json!({"value": 1})),
                        ("write-call-2", "test.write", json!({"value": 2})),
                    ],
                ),
            )])),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let stager = Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider,
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            stager.clone(),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("parallel mutation request should close safely");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 1,
                total_tool_calls: 2,
            }
        );
        assert_eq!(stager.calls.load(Ordering::SeqCst), 0);
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    }

    #[tokio::test]
    async fn final_allowed_provider_turn_cannot_stage_an_unfinishable_mutation() {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &lease,
                    None,
                    "last-allowed-response",
                    vec![("write-call", "test.write", json!({"value": 7}))],
                ),
            )])),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let stager = Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider,
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            stager.clone(),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits_with_provider_turns(1),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("unfinishable mutation should close without human staging");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 1,
                total_tool_calls: 1,
            }
        );
        assert_eq!(stager.calls.load(Ordering::SeqCst), 0);
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    }

    #[tokio::test]
    async fn adopted_mutation_result_is_consumed_before_the_next_provider_turn() {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let control = Arc::new(TestCheckpointControl {
            adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        });
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &claimed,
                    Some("test-previous-response".to_owned()),
                    "supervised-final-response",
                    Vec::new(),
                ),
            )])),
            require_checkpoint_cleared: true,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let run = Arc::new(TestRunControl::new());
        let planner = Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            control.clone(),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            planner.clone(),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("adopted supervised result should continue once");

        assert!(matches!(
            outcome,
            AiSupervisedAgentRunOutcome::Completed {
                provider_turns: 2,
                total_tool_calls: 1,
                ..
            }
        ));
        assert!(control.consumed.load(Ordering::SeqCst));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![(
                crate::AiProviderRunBinding::from_lease(&claimed).unwrap(),
                crate::AiProviderRunCloseReason::Completed
            )]
        );
        assert_eq!(run.final_states(), vec![AiRunState::Completed]);
    }

    /// Subscription checkpoint control whose final durable-wait admission
    /// refuses `test-call` once `refuse` is set.
    struct GatedSubscriptionCheckpointControl {
        inner: TestSubscriptionCheckpointControl,
        refuse: Arc<AtomicBool>,
        refuse_on_consume: bool,
        admissions: AtomicUsize,
    }

    #[async_trait]
    impl AiAgentSupervisedCheckpointControl for GatedSubscriptionCheckpointControl {
        async fn adopt(
            &self,
            lease: &AiRunLease,
        ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
            self.inner.adopt(lease).await
        }

        async fn consume(
            &self,
            lease: &AiRunLease,
            adopted: &AiAdoptedSupervisedToolBatch,
        ) -> Result<AiRunLease, AiError> {
            self.inner.consume(lease, adopted).await
        }

        async fn adopt_subscription(
            &self,
            lease: &AiRunLease,
        ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
            self.inner.adopt_subscription(lease).await
        }

        async fn consume_subscription(
            &self,
            lease: &AiRunLease,
            adopted: &crate::AiAdoptedReadOnlyToolBatch,
        ) -> Result<AiRunLease, AiError> {
            let consumed = self.inner.consume_subscription(lease, adopted).await;
            if self.refuse_on_consume {
                self.refuse.store(true, Ordering::SeqCst);
            }
            consumed
        }

        async fn admit_subscription_results(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
            self.admissions.fetch_add(1, Ordering::SeqCst);
            Ok(if self.refuse.load(Ordering::SeqCst) {
                vec![crate::AiWithheldSubscriptionResult::new(
                    "test-call",
                    crate::AiSubscriptionResultRefusal::AuthorityRevoked,
                )]
            } else {
                Vec::new()
            })
        }

        async fn subscription_adoption_egress_denied_closed(
            &self,
            lease: &AiRunLease,
        ) -> Result<bool, AiError> {
            self.inner
                .subscription_adoption_egress_denied_closed(lease)
                .await
        }
    }

    /// The final durable-wait admission runs after consumption, the
    /// post-consumption rule resolution and the provider-session reclaim,
    /// immediately before provider dispatch. A change committed during
    /// consumption, or during the reclaim of a retained session (which is
    /// then cleaned up), refuses the resumed delivery and nothing reaches the
    /// provider.
    #[tokio::test]
    async fn a_change_after_consumption_or_reclaim_refuses_the_resumed_subscription() {
        for retained in [false, true] {
            let base = AiRunLease::test_running(principal_reference());
            let checkpoint_id = Uuid::new_v4();
            let claimed = base.test_with_checkpoint(checkpoint_id);
            let run = Arc::new(TestRunControl::new());
            let reclaimed = Arc::new(AtomicBool::new(false));
            let refuse = if retained {
                reclaimed.clone()
            } else {
                Arc::new(AtomicBool::new(false))
            };
            let control = Arc::new(GatedSubscriptionCheckpointControl {
                inner: TestSubscriptionCheckpointControl {
                    adopted: Mutex::new(Some(adopted_subscription_checkpoint(
                        &base,
                        checkpoint_id,
                    ))),
                    consumed: AtomicBool::new(false),
                },
                refuse,
                refuse_on_consume: !retained,
                admissions: AtomicUsize::new(0),
            });
            let stager = Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            });
            let checkpoints = Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            });
            let (coordinator, provider_calls, sessions) = if retained {
                let descriptor = retained_descriptor();
                let claim = retained_claim(&claimed, descriptor.clone());
                let provider = Arc::new(RetainedSupervisedProviderExecutor {
                    result: Mutex::new(None),
                    claim: claim.clone(),
                    reclaimed: reclaimed.clone(),
                    calls: AtomicUsize::new(0),
                });
                let sessions = Arc::new(RetainedSupervisedSessionService {
                    claim: Mutex::new(Some(claim)),
                    run: run.clone(),
                    reclaimed: reclaimed.clone(),
                    commits: AtomicUsize::new(0),
                    cleanups: AtomicUsize::new(0),
                });
                let coordinator = AiSupervisedAgentCoordinator::new(
                    run.clone(),
                    provider.clone(),
                    Arc::new(TestOutputWriter),
                    checkpoints,
                    control.clone(),
                    stager,
                    unused_automatic(),
                    unused_resume(),
                    Arc::new(TestRuleResolver),
                    Arc::new(RetainedSupervisedPlanner {
                        scope: test_scope(),
                        route: test_route(),
                        provider_session: crate::AiProviderSessionTurnPlan::new(
                            descriptor,
                            "c".repeat(64),
                        )
                        .expect("retained plan should validate"),
                        continuation_count: AtomicUsize::new(0),
                    }),
                    Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
                    limits(),
                )
                .with_provider_session_service(sessions.clone());
                let calls: Box<dyn Fn() -> usize> =
                    Box::new(move || provider.calls.load(Ordering::SeqCst));
                (coordinator, calls, Some(sessions))
            } else {
                let provider = Arc::new(TestProviderExecutor {
                    responses: Mutex::new(VecDeque::new()),
                    require_checkpoint_cleared: true,
                    calls: AtomicUsize::new(0),
                    closed: Mutex::new(Vec::new()),
                });
                let coordinator = AiSupervisedAgentCoordinator::new(
                    run.clone(),
                    provider.clone(),
                    Arc::new(TestOutputWriter),
                    checkpoints,
                    control.clone(),
                    stager,
                    unused_automatic(),
                    unused_resume(),
                    Arc::new(TestRuleResolver),
                    Arc::new(TestPlanner {
                        scope: test_scope(),
                        route: test_route(),
                        continuation_count: AtomicUsize::new(0),
                    }),
                    Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
                    limits(),
                );
                let calls: Box<dyn Fn() -> usize> =
                    Box::new(move || provider.calls.load(Ordering::SeqCst));
                (coordinator, calls, None)
            };
            let outcome = coordinator
                .execute_claimed(&claimed)
                .await
                .expect("a refused delivery closes the run");
            assert!(
                matches!(outcome, AiSupervisedAgentRunOutcome::Failed { .. }),
                "retained {retained}: {outcome:?}"
            );
            assert!(control.inner.consumed.load(Ordering::SeqCst));
            assert_eq!(control.admissions.load(Ordering::SeqCst), 1);
            assert_eq!(run.final_states(), vec![AiRunState::Failed]);
            assert_eq!(
                run.final_codes(),
                vec![(
                    "subscription_authority_revoked".to_owned(),
                    Some("subscription_authority_revoked".to_owned())
                )]
            );
            assert_eq!(provider_calls(), 0, "nothing reached the provider");
            if let Some(sessions) = sessions {
                assert!(sessions.reclaimed.load(Ordering::SeqCst));
                assert_eq!(sessions.cleanups.load(Ordering::SeqCst), 1);
            }
        }
    }

    /// Checkpoint control whose subscription adoption fails with one fixed
    /// error, as a wait service does for a removed or replaced capability.
    struct RefusingSubscriptionCheckpointControl {
        stale: bool,
    }

    #[async_trait]
    impl AiAgentSupervisedCheckpointControl for RefusingSubscriptionCheckpointControl {
        async fn admit_subscription_results(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
            Ok(Vec::new())
        }

        async fn subscription_adoption_egress_denied_closed(
            &self,
            _lease: &AiRunLease,
        ) -> Result<bool, AiError> {
            Ok(false)
        }

        async fn adopt(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
            Ok(None)
        }

        async fn consume(
            &self,
            _lease: &AiRunLease,
            _adopted: &AiAdoptedSupervisedToolBatch,
        ) -> Result<AiRunLease, AiError> {
            Err(AiError::Conflict)
        }

        async fn adopt_subscription(
            &self,
            _lease: &AiRunLease,
        ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
            Err(if self.stale {
                AiError::InvalidInput(crate::AI_CAPABILITY_STALE.to_owned())
            } else {
                AiError::Conflict
            })
        }
    }

    /// A resumed subscription whose capability became stale records
    /// `capability_stale` as its durable recovery code; every other adoption
    /// failure keeps the generic code.
    #[tokio::test]
    async fn a_stale_subscription_at_adoption_records_capability_stale() {
        for (stale, expected) in [
            (true, "capability_stale"),
            (false, "classified_mutation_checkpoint_adoption_failed"),
        ] {
            let base = AiRunLease::test_running(principal_reference());
            let claimed = base.test_with_checkpoint(Uuid::new_v4());
            let provider = Arc::new(TestProviderExecutor {
                responses: Mutex::new(VecDeque::new()),
                require_checkpoint_cleared: true,
                calls: AtomicUsize::new(0),
                closed: Mutex::new(Vec::new()),
            });
            let run = Arc::new(TestRunControl::new());
            let coordinator = AiSupervisedAgentCoordinator::new(
                run.clone(),
                provider.clone(),
                Arc::new(TestOutputWriter),
                Arc::new(TestCheckpointWriter {
                    provider_checkpoints: AtomicUsize::new(0),
                }),
                Arc::new(RefusingSubscriptionCheckpointControl { stale }),
                Arc::new(TestApprovalStager {
                    calls: AtomicUsize::new(0),
                    saw_checkpoint: AtomicBool::new(false),
                }),
                unused_automatic(),
                unused_resume(),
                Arc::new(TestRuleResolver),
                Arc::new(TestPlanner {
                    scope: test_scope(),
                    route: test_route(),
                    continuation_count: AtomicUsize::new(0),
                }),
                Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
                limits(),
            );
            let outcome = coordinator
                .execute_claimed(&claimed)
                .await
                .expect("a refused adoption closes the run");
            assert!(
                matches!(
                    outcome,
                    AiSupervisedAgentRunOutcome::RecoveryRequired { .. }
                ),
                "{outcome:?}"
            );
            assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
            assert_eq!(
                run.final_codes(),
                vec![(expected.to_owned(), Some(expected.to_owned()))]
            );
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn resumed_subscription_cannot_bypass_approval_required_mutation_policy() {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let control = Arc::new(TestSubscriptionCheckpointControl {
            adopted: Mutex::new(Some(adopted_subscription_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        });
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &claimed,
                    Some("test-previous-response".to_owned()),
                    "subscription-resume-response",
                    vec![("write-after-event", "test.write", json!({"value": 7}))],
                ),
            )])),
            require_checkpoint_cleared: true,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let run = Arc::new(TestRunControl::new());
        let planner = Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        });
        let stager = Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            control.clone(),
            stager.clone(),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            planner.clone(),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("resumed subscription should retain mutation classification");

        assert!(matches!(
            outcome,
            AiSupervisedAgentRunOutcome::WaitingApproval {
                provider_turns: 2,
                total_tool_calls: 2,
                ..
            }
        ));
        assert!(control.consumed.load(Ordering::SeqCst));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(stager.calls.load(Ordering::SeqCst), 1);
        assert!(stager.saw_checkpoint.load(Ordering::SeqCst));
        assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
        assert!(run.final_states().is_empty());
    }

    #[tokio::test]
    async fn rule_change_after_checkpoint_consumption_blocks_provider_transport() {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let control = Arc::new(TestCheckpointControl {
            adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        });
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &claimed,
                    Some("test-previous-response".to_owned()),
                    "must-not-run",
                    Vec::new(),
                ),
            )])),
            require_checkpoint_cleared: true,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let run = Arc::new(TestRunControl::new());
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            control.clone(),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(ChangingRuleResolver(AtomicUsize::new(0))),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("changed rule should close without provider transport");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 1,
                total_tool_calls: 1,
            }
        );
        assert!(control.consumed.load(Ordering::SeqCst));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.remaining_responses(), 1);
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    }

    #[tokio::test]
    async fn exhausted_turn_limit_preserves_the_unconsumed_checkpoint() {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let control = Arc::new(TestCheckpointControl {
            adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        });
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(
                    &claimed,
                    Some("test-previous-response".to_owned()),
                    "must-not-run",
                    Vec::new(),
                ),
            )])),
            require_checkpoint_cleared: true,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let run = Arc::new(TestRunControl::new());
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            control.clone(),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits_with_provider_turns(1),
        );

        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("exhausted loop should close without consuming the checkpoint");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 1,
                total_tool_calls: 1,
            }
        );
        assert!(!control.consumed.load(Ordering::SeqCst));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.remaining_responses(), 1);
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    }

    #[tokio::test]
    async fn ambiguous_approved_mutation_never_reenters_the_provider() {
        let lease = AiRunLease::test_running(principal_reference());
        let claim =
            crate::AiApprovedRunClaim::test_claim(lease.test_with_state(AiRunState::WaitingTool));
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(
                crate::AiProviderCallResult::test_result(&lease, None, "must-not-run", Vec::new()),
            )])),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let run = Arc::new(TestRunControl::new());
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            Arc::new(TestResumeExecutor {
                outcome: Mutex::new(Some(AiSupervisedResumeOutcome::RecoveryRequired {
                    tool_call_id: claim.tool_call_id(),
                    provider_turns: 3,
                    total_tool_calls: 2,
                })),
            }),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_approved_claim(&claim)
            .await
            .expect("ambiguous mutation should already be durably closed");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::RecoveryRequired {
                phase: AiAgentRecoveryPhase::ApplicationTool,
                provider_turns: 3,
                total_tool_calls: 2,
            }
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.remaining_responses(), 1);
        assert!(run.final_states().is_empty());
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![(
                crate::AiProviderRunBinding::from_lease(claim.lease()).unwrap(),
                crate::AiProviderRunCloseReason::RecoveryRequired
            )]
        );
    }

    /// Planner whose initial and continuation plans both return one error.
    struct FailingPlanner {
        error: fn() -> AiError,
    }

    #[async_trait]
    impl AiSupervisedAgentTurnPlanner for FailingPlanner {
        async fn initial_plan(&self, _: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            Err((self.error)())
        }

        async fn continuation_plan(
            &self,
            _: &AiRunLease,
            _: u32,
            _: AiAgentContinuation,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            Err((self.error)())
        }
    }

    /// Planner that returns a continuation plan for an initial turn.
    struct ContinuationAsInitialPlanner;

    #[async_trait]
    impl AiSupervisedAgentTurnPlanner for ContinuationAsInitialPlanner {
        async fn initial_plan(
            &self,
            lease: &AiRunLease,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            AiSupervisedAgentTurnPlan::new(
                AiProviderCallPlan::test_supervised_plan(lease, test_scope(), true),
                test_route(),
                test_rules(test_scope()),
                false,
            )
        }

        async fn continuation_plan(
            &self,
            _: &AiRunLease,
            _: u32,
            _: AiAgentContinuation,
        ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
            Err(AiError::Conflict)
        }
    }

    /// Captures `warn!` events as rendered field lists for the current thread.
    #[derive(Clone, Default)]
    struct WarningCapture(Arc<Mutex<Vec<String>>>);

    impl WarningCapture {
        fn events(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    struct FieldRenderer<'a>(&'a mut String);

    impl tracing::field::Visit for FieldRenderer<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            use std::fmt::Write as _;
            let _ = write!(self.0, "{}={:?} ", field.name(), value);
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            use std::fmt::Write as _;
            let _ = write!(self.0, "{}={} ", field.name(), value);
        }
    }

    impl tracing::Subscriber for WarningCapture {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut rendered = String::new();
            event.record(&mut FieldRenderer(&mut rendered));
            self.0.lock().unwrap().push(rendered);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn coordinator_with_planner(
        run: Arc<TestRunControl>,
        provider: Arc<TestProviderExecutor>,
        control: Arc<TestCheckpointControl>,
        planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
    ) -> AiSupervisedAgentCoordinator {
        AiSupervisedAgentCoordinator::new(
            run,
            provider,
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            control,
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            planner,
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        )
    }

    fn idle_provider() -> Arc<TestProviderExecutor> {
        Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::new()),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        })
    }

    fn empty_checkpoints() -> Arc<TestCheckpointControl> {
        Arc::new(TestCheckpointControl {
            adopted: Mutex::new(None),
            consumed: AtomicBool::new(false),
        })
    }

    #[tokio::test]
    async fn initial_planner_errors_are_persisted_by_variant_logged_and_retryable() {
        type PlannerErrorCase = (fn() -> AiError, &'static str);
        let cases: [PlannerErrorCase; 7] = [
            (|| AiError::BudgetDenied, "budget_denied"),
            (|| AiError::EgressDenied, "egress_denied"),
            (|| AiError::Conflict, "conflict"),
            (|| AiError::Forbidden, "forbidden"),
            (
                || AiError::InvalidConfiguration("private host detail".to_owned()),
                "invalid_configuration",
            ),
            (
                || AiError::InvalidInput("private host detail".to_owned()),
                "invalid_input",
            ),
            (
                || AiError::PreTransportBudgetDenied,
                "pre_transport_budget_denied",
            ),
        ];
        for (error, classification) in cases {
            let lease = AiRunLease::test_running(principal_reference());
            let run = Arc::new(TestRunControl::new());
            let provider = idle_provider();
            let coordinator = coordinator_with_planner(
                run.clone(),
                provider.clone(),
                empty_checkpoints(),
                Arc::new(FailingPlanner { error }),
            );
            let capture = WarningCapture::default();
            let outcome = {
                let _guard = tracing::subscriber::set_default(capture.clone());
                coordinator
                    .execute_claimed(&lease)
                    .await
                    .expect("a planner refusal is a durable terminal failure")
            };

            assert_eq!(
                outcome,
                AiSupervisedAgentRunOutcome::Failed {
                    provider_turns: 0,
                    total_tool_calls: 0,
                }
            );
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
            let code = format!("supervised_initial_plan_failed:{classification}");
            assert_eq!(run.final_states(), vec![AiRunState::Failed]);
            assert_eq!(run.final_codes(), vec![(code.clone(), Some(code.clone()))]);
            let warnings = capture.events();
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            assert!(warnings[0].contains(&format!("run_id={}", lease.run_id().0)));
            assert!(warnings[0].contains("code=supervised_initial_plan_failed"));
            assert!(warnings[0].contains(&format!("error={classification}")));
            assert!(!warnings[0].contains("private host detail"));
            // Planning precedes every reservation, so committed rows show no
            // possible dispatch and the client is offered a retry.
            assert_eq!(
                crate::classify_run_retry(
                    crate::AiRunRetryEvidence {
                        terminal: crate::AiRunTerminalEvent::Failed,
                        produced_assistant_output: false,
                        provider_dispatch_possible: false,
                        consequential_tool_dispatch_possible: false,
                    },
                    Some(&code),
                ),
                crate::AiRunRetryAdmission::Allowed
            );
        }
    }

    #[tokio::test]
    async fn initial_continuation_plan_is_a_distinct_logged_failure() {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = idle_provider();
        let coordinator = coordinator_with_planner(
            run.clone(),
            provider.clone(),
            empty_checkpoints(),
            Arc::new(ContinuationAsInitialPlanner),
        );
        let capture = WarningCapture::default();
        {
            let _guard = tracing::subscriber::set_default(capture.clone());
            coordinator
                .execute_claimed(&lease)
                .await
                .expect("a phase-invalid plan is a durable terminal failure");
        }

        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        let code = "supervised_initial_plan_phase_invalid".to_owned();
        assert_eq!(run.final_codes(), vec![(code.clone(), Some(code.clone()))]);
        let warnings = capture.events();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(&format!("code={code}")));
        assert!(crate::is_initial_planning_failure_code(&code));
    }

    #[tokio::test]
    async fn continuation_planner_error_is_persisted_by_variant_and_stays_refused() {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let control = Arc::new(TestCheckpointControl {
            adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
            consumed: AtomicBool::new(false),
        });
        let run = Arc::new(TestRunControl::new());
        let provider = idle_provider();
        let coordinator = coordinator_with_planner(
            run.clone(),
            provider.clone(),
            control.clone(),
            Arc::new(FailingPlanner {
                error: || AiError::BudgetDenied,
            }),
        );

        coordinator
            .execute_claimed(&claimed)
            .await
            .expect("a continuation planner refusal is a durable terminal failure");

        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert!(!control.consumed.load(Ordering::SeqCst));
        let code = "supervised_continuation_plan_failed:budget_denied".to_owned();
        assert_eq!(run.final_codes(), vec![(code.clone(), Some(code.clone()))]);
        // An earlier turn already crossed the provider boundary, so this run
        // is not proven safe to author again.
        assert!(!crate::is_initial_planning_failure_code(&code));
        assert_eq!(
            crate::classify_run_retry(
                crate::AiRunRetryEvidence {
                    terminal: crate::AiRunTerminalEvent::Failed,
                    produced_assistant_output: false,
                    provider_dispatch_possible: true,
                    consequential_tool_dispatch_possible: false,
                },
                Some(&code),
            ),
            crate::AiRunRetryAdmission::RefusedUncertain
        );
    }

    #[test]
    fn supervised_turn_rejects_a_read_only_provider_plan() {
        let lease = AiRunLease::test_running(principal_reference());
        let result = AiSupervisedAgentTurnPlan::new(
            AiProviderCallPlan::test_plan(&lease, test_scope(), false),
            test_route(),
            test_rules(test_scope()),
            false,
        );

        assert!(matches!(result, Err(AiError::InvalidInput(_))));
    }

    #[test]
    fn limits_reject_unbounded_approval_waits() {
        let result = AiSupervisedAgentCoordinatorLimits::new(
            AiAgentLoopLimits::new(4, 8).expect("test loop limits should validate"),
            Duration::seconds(1),
            Duration::days(2),
            false,
        );

        assert!(matches!(result, Err(AiError::InvalidConfiguration(_))));
    }
}
