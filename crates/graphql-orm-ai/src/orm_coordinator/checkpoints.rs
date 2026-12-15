//! Protected checkpoint persistence, adoption, and adopted tool batches.

use async_trait::async_trait;
use uuid::Uuid;

use crate::{
    AiAgentContinuation, AiError, AiPersistedApplicationToolCall, AiProviderCallResult,
    AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

/// Protected fenced checkpoint persistence for replay-safe coordinator phases.
///
/// A successful write proves only that an exact provider result or completed
/// read-only tool batch, current rule fingerprint, and cumulative rule-budget
/// counters are durably protected under the current attempt fence. It does not
/// itself authorize generation adoption or external replay.
#[async_trait]
pub trait AiAgentCheckpointWriter: Send + Sync {
    /// Persists one normalized provider turn before output or tools consume it.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing, unsettled budget usage, current
    /// access/protection denial, malformed state, or persistence failure.
    #[allow(clippy::too_many_arguments)]
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError>;

    /// Persists one exact complete model-visible read-only tool batch.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless every result is protected, separately
    /// egress-authorized, durably complete, and bound to the current fence and
    /// preceding provider response or exact stateless conversation chain.
    #[allow(clippy::too_many_arguments)]
    async fn persist_tool_batch(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        completed_tools: &[AiPersistedApplicationToolCall],
        continuation: &AiAgentContinuation,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError>;

    /// Persists one exact completed automatic mutation before any provider
    /// continuation can observe its result.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the exact non-idempotent result is already
    /// durably complete, protected, egress-authorized, and bound to the
    /// current provider response, lease, rules, and target authority.
    #[allow(clippy::too_many_arguments)]
    async fn persist_automatic_mutation_batch(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _completed_tool: &AiPersistedApplicationToolCall,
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

/// Protected state recovered from one exact completed read-only tool batch.
///
/// Fields are private so a host cannot manufacture resume counters, response
/// chaining, rule usage, or model-visible tool results. Adoption applies only
/// to exact completed provider-retained or bounded stateless read-only tool
/// batches. It proves the prior batch's durable integrity under current
/// access, rule, and protection policy; it does not authorize the next
/// provider request, budget, or egress decision.
#[derive(Clone, Debug)]
pub struct AiAdoptedReadOnlyToolBatch {
    pub(super) checkpoint_id: Uuid,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) continuation: AiAgentContinuation,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
}

impl AiAdoptedReadOnlyToolBatch {
    pub(crate) fn new(
        checkpoint_id: Uuid,
        provider_turns: u32,
        total_tool_calls: u32,
        scope: AiScope,
        continuation: AiAgentContinuation,
        rule_fingerprint: String,
        rule_usage: AiRuleRunUsage,
    ) -> Self {
        Self {
            checkpoint_id,
            provider_turns,
            total_tool_calls,
            scope,
            continuation,
            rule_fingerprint,
            rule_usage,
        }
    }

    /// Immutable checkpoint selected for one-shot adoption.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// Number of accepted provider turns preceding the adopted batch.
    pub const fn provider_turns(&self) -> u32 {
        self.provider_turns
    }

    /// Number of resolved application-tool calls preceding the adopted batch.
    pub const fn total_tool_calls(&self) -> u32 {
        self.total_tool_calls
    }

    /// Application-defined scope reauthorized during adoption.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact current hierarchical-rule fingerprint revalidated at adoption.
    pub fn rule_fingerprint(&self) -> &str {
        &self.rule_fingerprint
    }

    /// Cumulative authoritative rule-budget usage through this checkpoint.
    pub const fn rule_usage(&self) -> AiRuleRunUsage {
        self.rule_usage
    }

    pub(crate) fn continuation(&self) -> &AiAgentContinuation {
        &self.continuation
    }
}

/// Current-authority proof for one completed automatic mutation result.
///
/// This is deliberately distinct from a read-only tool-batch proof. It binds
/// one exact non-idempotent result that was durably checkpointed after the
/// effect, and permits only one checkpoint consumption before continuation.
/// It never authorizes executing or replaying the mutation.
#[derive(Clone, Debug)]
pub struct AiAdoptedAutomaticMutationBatch {
    inner: AiAdoptedReadOnlyToolBatch,
}

impl AiAdoptedAutomaticMutationBatch {
    pub(crate) const fn new(inner: AiAdoptedReadOnlyToolBatch) -> Self {
        Self { inner }
    }

    /// Immutable automatic-mutation checkpoint selected for adoption.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.inner.checkpoint_id()
    }

    /// Accepted provider turns preceding the adopted result.
    pub const fn provider_turns(&self) -> u32 {
        self.inner.provider_turns()
    }

    /// Completed tool-call count through the adopted result.
    pub const fn total_tool_calls(&self) -> u32 {
        self.inner.total_tool_calls()
    }

    /// Application scope reauthorized during adoption.
    pub fn scope(&self) -> &AiScope {
        self.inner.scope()
    }

    /// Exact current hierarchical-rule fingerprint.
    pub fn rule_fingerprint(&self) -> &str {
        self.inner.rule_fingerprint()
    }

    /// Cumulative authoritative rule usage through this checkpoint.
    pub const fn rule_usage(&self) -> AiRuleRunUsage {
        self.inner.rule_usage()
    }

    pub(crate) fn continuation(&self) -> &AiAgentContinuation {
        self.inner.continuation()
    }
}

/// Current-authority adoption and one-shot consumption of protected tool
/// checkpoints, including bounded stateless histories whose every original
/// tool, budget, protected payload, and egress row remains exact.
#[async_trait]
pub trait AiAgentCheckpointAdopter: Send + Sync {
    /// Opens and validates the linked completed tool batch, when present.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing, current access/protection
    /// denial, malformed protected state, or any mismatch with durable budget,
    /// tool, step, disclosure, or egress records.
    ///
    /// [`AiError::PersistenceFailed`] and [`AiError::RuntimeNotReady`] mean that
    /// nothing could be decided now: the coordinator stops without closing the
    /// run, so that another attempt tries again, up to the run's retry limit.
    /// Return any other error when the checkpoint must not be tried again.
    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError>;

    /// Atomically consumes one validated checkpoint before provider transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the checkpoint remains linked to the exact
    /// current lease and can be cleared through its row-version fence. The
    /// temporary errors of [`Self::adopt_tool_batch`] apply here too.
    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError>;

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

    /// Reports whether an [`AiError::EgressDenied`] returned by
    /// [`Self::adopt_tool_batch`] already durably closed the subscription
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
}
