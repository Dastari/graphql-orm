//! Protected generated-ORM persistence for bounded subscription waits.

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::retry_transaction;
use crate::orm_support::{
    content_context, map_orm, map_transaction, principal_identity, record_scope,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agql_auth::{Clock, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use futures::StreamExt;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::orm_runs::{
    append_attempt_outcome, append_terminal_run_event, canonical_second,
    coordinator_checkpoint_hash, exact_state, load_and_validate_active_lease,
};
use crate::orm_sessions::map_protection;
use crate::orm_tools::{
    ResolvedApplicationCall, canonical_json_hash, offered_broker_operation, provider_call_key,
    row_records_parts, valid_provider_identity,
};
use crate::persistence::*;
use crate::{
    AiAgentRuleResolution, AiContentProtectionPolicy, AiDataSourceRef, AiDisclosureSchema,
    AiEgressDecisionAudit, AiEgressManifest, AiError, AiGraphqlSubscriptionCondition,
    AiProviderCallResult, AiReplayableSubscriptionEvent, AiReplayableSubscriptionOpenRequest,
    AiReplayableSubscriptionSourceItem, AiReplayableSubscriptionSourceRegistry,
    AiRulePolicyService, AiRuleRunUsage, AiRunLease, AiRunState, AiScope, AiSessionAction,
    AiSessionId, AiSourceTrust, AiSubscriptionReplayPosition, AiSubscriptionWaiterId, AiToolCallId,
    AiToolDescriptor, AiToolId, AiToolOperationDomain, AiToolOperationKind,
    AiToolResultEgressRoute, ContentProtectionContext, DataClassification,
    GraphqlInvocationContext, ModelContinuation, OrmAiRunService, ProtectedContentEnvelope,
    ToolGraphqlRequest, ToolMaturity, ai_scope_key,
};

const MAXIMUM_SAFE_FINGERPRINT_BYTES: usize = 64;
const REPEAT_FAILURE_WARN_COOLDOWN_SECONDS: i64 = 60;
const MAXIMUM_TRACKED_FAILURE_STATES: usize = 1_024;
const FAILURE_KIND_CLAIM_FAILED: u8 = 1 << 0;
const FAILURE_KIND_QUARANTINE_FAILED: u8 = 1 << 1;
const FAILURE_KIND_OTHER: u8 = 1 << 2;

fn failure_kind_bit(audit_action: &'static str) -> u8 {
    match audit_action {
        "ai.subscription_wait.claim_candidate_failed" => FAILURE_KIND_CLAIM_FAILED,
        "ai.subscription_wait.claim_quarantine_failed" => FAILURE_KIND_QUARANTINE_FAILED,
        _ => FAILURE_KIND_OTHER,
    }
}

/// Derives Changed predicate projection options from the ORM database and
/// generated entity metadata of the exact GraphQL target.
///
/// Call this with the database used to build the target schema, and rebuild
/// the catalogue after any change to its authorization configuration.
/// Registered entity, row and field callbacks may need a resolver context
/// or a row, so their presence closes predicate projection for this target.
/// Entity metadata omitted by the host also leaves its predicates closed.
pub fn orm_subscription_capability_options<B: graphql_orm::graphql::orm::OrmBackend>(
    database: &Database<B>,
    entities: &[&graphql_orm::graphql::orm::EntityMetadata],
    options: crate::AiGraphqlQueryCapabilityOptions,
) -> crate::AiGraphqlQueryCapabilityOptions {
    use graphql_orm::graphql::auth::AuthorizationMode;

    let guarded = database.entity_policy().is_some()
        || database.row_policy().is_some()
        || database.field_policy().is_some()
        || database.authorization_mode()
            == AuthorizationMode::ExplicitPolicyForAllExposedOperations;
    options.with_unguarded_changed_entities(
        entities
            .iter()
            .filter(|entity| !guarded && entity.read_policy.is_none())
            .map(|entity| entity.entity_name.to_owned()),
    )
}

/// Deployment-owned persistence and worker ceilings for durable waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSubscriptionWaitLimits {
    claim_ttl: Duration,
    maximum_principal_age: Duration,
    maximum_candidate_scan: usize,
    maximum_transaction_retries: usize,
    maximum_protected_request_bytes: usize,
    maximum_event_bytes: usize,
}

impl AiSubscriptionWaitLimits {
    /// Creates validated waiter limits.
    ///
    /// # Errors
    ///
    /// Returns an error unless durations are positive and at most one hour,
    /// candidate scans are `1..=256`, transaction retries are at most 16 and
    /// protected request/event ceilings are `1..=64 MiB`.
    pub fn new(
        claim_ttl: Duration,
        maximum_principal_age: Duration,
        maximum_candidate_scan: usize,
        maximum_transaction_retries: usize,
        maximum_protected_request_bytes: usize,
        maximum_event_bytes: usize,
    ) -> Result<Self, AiError> {
        const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
        if !claim_ttl.is_positive()
            || claim_ttl > Duration::hours(1)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
            || !(1..=256).contains(&maximum_candidate_scan)
            || maximum_transaction_retries > 16
            || !(1..=MAXIMUM_BYTES).contains(&maximum_protected_request_bytes)
            || !(1..=MAXIMUM_BYTES).contains(&maximum_event_bytes)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid durable subscription-wait limits".to_owned(),
            ));
        }
        Ok(Self {
            claim_ttl,
            maximum_principal_age,
            maximum_candidate_scan,
            maximum_transaction_retries,
            maximum_protected_request_bytes,
            maximum_event_bytes,
        })
    }

    /// Waiter-worker lease duration. This is never a run/provider lease.
    pub const fn claim_ttl(self) -> Duration {
        self.claim_ttl
    }

    /// Maximum waiter rows considered by one claim pass.
    pub const fn maximum_candidate_scan(self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiSubscriptionWaitLimits {
    fn default() -> Self {
        Self {
            claim_ttl: Duration::minutes(2),
            maximum_principal_age: Duration::minutes(5),
            maximum_candidate_scan: 50,
            maximum_transaction_retries: 4,
            maximum_protected_request_bytes: 512 * 1024,
            maximum_event_bytes: 512 * 1024,
        }
    }
}

/// Server-owned provider/checkpoint context needed to resume one wait result.
#[derive(Clone, Debug)]
pub struct AiSubscriptionWaitRegistrationContext {
    scope: AiScope,
    correlation_id: String,
    result_egress_route: AiToolResultEgressRoute,
    rules: AiAgentRuleResolution,
    rule_usage: AiRuleRunUsage,
    provider_turns: u32,
    total_tool_calls: u32,
    delivery: Option<crate::AiCapabilityDeliveryTurn>,
}

impl AiSubscriptionWaitRegistrationContext {
    /// Creates the exact continuation context observed after a provider turn.
    ///
    /// # Errors
    ///
    /// Returns an error for empty/oversized correlation, mismatched scope or
    /// zero provider/tool counts.
    pub fn new(
        scope: AiScope,
        correlation_id: impl Into<String>,
        result_egress_route: AiToolResultEgressRoute,
        rules: AiAgentRuleResolution,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<Self, AiError> {
        let correlation_id = correlation_id.into();
        if scope.kind.trim().is_empty()
            || scope.id.trim().is_empty()
            || rules.rules().target_scope() != &scope
            || provider_turns == 0
            || total_tool_calls == 0
            || correlation_id.is_empty()
            || correlation_id.len() > 1_024
            || correlation_id.chars().any(char::is_control)
            || rule_usage.provider_calls() != u64::from(provider_turns)
        {
            return Err(AiError::InvalidInput(
                "invalid subscription-wait continuation context".to_owned(),
            ));
        }
        Ok(Self {
            scope,
            correlation_id,
            result_egress_route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            delivery: None,
        })
    }

    /// Attaches the fixed-broker delivery turn the provider turn was offered,
    /// so [`OrmAiSubscriptionWaitService::register_wait`] can resolve a
    /// `graphql.capabilities.execute` call that addresses a loaded generated
    /// subscription.
    ///
    /// The delivery is used only to resolve that call: the exact offered
    /// broker definition, the loaded binding, the current index and host
    /// capability policy. It is not authority. Registration then classifies
    /// the **resolved** subscription by its own fingerprint, never the
    /// broker's, and applies every check a direct subscription call gets.
    /// The session must opt in with
    /// [`crate::AiCapabilityBrokerSession::with_brokered_subscriptions`];
    /// without the delivery, or without the opt-in, a broker call is refused.
    #[must_use]
    pub fn with_capability_delivery(mut self, delivery: crate::AiCapabilityDeliveryTurn) -> Self {
        self.delivery = Some(delivery);
        self
    }
}

/// Durable proof that a run released all coordinator/provider resources and
/// entered `WaitingSubscription`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRegisteredSubscriptionWait {
    waiter_id: AiSubscriptionWaiterId,
    tool_call_id: AiToolCallId,
    run_id: crate::AiRunId,
    expires_at: OffsetDateTime,
    waiter_fingerprint: String,
}

impl AiRegisteredSubscriptionWait {
    /// Durable waiter ID.
    pub const fn waiter_id(&self) -> AiSubscriptionWaiterId {
        self.waiter_id
    }

    /// Provider tool call completed by the eventual outcome.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Suspended run ID.
    pub const fn run_id(&self) -> crate::AiRunId {
        self.run_id
    }

    /// Exclusive timeout.
    pub const fn expires_at(&self) -> OffsetDateTime {
        self.expires_at
    }

    /// Complete immutable waiter binding fingerprint.
    pub fn waiter_fingerprint(&self) -> &str {
        &self.waiter_fingerprint
    }
}

/// Why a provider turn must not carry one durable-wait result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionResultRefusal {
    /// The subscription, or its broker entry, was removed or replaced.
    CapabilityStale,
    /// Current authority, broker host policy included, no longer admits it.
    AuthorityRevoked,
}

impl AiSubscriptionResultRefusal {
    /// The durable code a refused delivery records: `capability_stale` or
    /// `subscription_authority_revoked`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::CapabilityStale => "capability_stale",
            Self::AuthorityRevoked => "subscription_authority_revoked",
        }
    }
}

/// One durable-wait result a provider turn must not carry, by the provider
/// call ID it answers.
///
/// A coordinator refuses a turn that would deliver it now, and replaces it
/// with a fixed withheld marker in stateless replay history. The payload is
/// never sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiWithheldSubscriptionResult {
    provider_call_id: String,
    refusal: AiSubscriptionResultRefusal,
}

impl AiWithheldSubscriptionResult {
    /// Creates one withheld result.
    pub fn new(provider_call_id: impl Into<String>, refusal: AiSubscriptionResultRefusal) -> Self {
        Self {
            provider_call_id: provider_call_id.into(),
            refusal,
        }
    }

    /// Provider call ID the result answers.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Why it is withheld.
    pub const fn refusal(&self) -> AiSubscriptionResultRefusal {
        self.refusal
    }
}

/// One unbracketed admission pass: the refused results, and each admitted
/// broker-routed wait's run with the index set it was admitted against.
#[derive(Default)]
struct AdmissionPass {
    brokered: bool,
    withheld: Vec<AiWithheldSubscriptionResult>,
    admitted: Vec<(crate::AiCapabilityRunBinding, String)>,
}

/// Fenced claim held by one bounded subscription-source worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiSubscriptionWaitClaim {
    waiter_id: AiSubscriptionWaiterId,
    run_id: crate::AiRunId,
    claim_generation: i64,
    claim_expires_at: OffsetDateTime,
    row_version: i64,
    worker_id: String,
}

impl AiSubscriptionWaitClaim {
    /// Claimed waiter.
    pub const fn waiter_id(&self) -> AiSubscriptionWaiterId {
        self.waiter_id
    }

    /// Suspended run.
    pub const fn run_id(&self) -> crate::AiRunId {
        self.run_id
    }

    /// Monotonic waiter-worker fence.
    pub const fn claim_generation(&self) -> i64 {
        self.claim_generation
    }

    /// Exclusive waiter-worker claim expiry.
    pub const fn claim_expires_at(&self) -> OffsetDateTime {
        self.claim_expires_at
    }
}

/// Result of one bounded waiter-worker pass.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionWaitWorkerOutcome {
    /// No eligible waiter exists.
    Idle,
    /// The source ended or became temporarily unavailable before a safe
    /// outcome; the exact cursor remains durable and the waiter is reclaimable.
    Waiting {
        /// Waiter left eligible for a later replay-then-live pass.
        waiter_id: AiSubscriptionWaiterId,
    },
    /// One exact event/timeout/event-limit outcome was atomically adopted and
    /// the existing run was placed on its ordinary queue.
    Queued {
        /// Adopted waiter.
        waiter_id: AiSubscriptionWaiterId,
        /// Existing run now eligible for a fresh ordinary claim.
        run_id: crate::AiRunId,
    },
    /// Retention reset or indeterminate protected state closed the run through
    /// the canonical recovery-required fence.
    RecoveryRequired {
        /// Closed waiter.
        waiter_id: AiSubscriptionWaiterId,
        /// Closed run.
        run_id: crate::AiRunId,
    },
    /// Cancellation, session deletion or current-authority loss closed the
    /// waiter without a provider continuation.
    Closed {
        /// Closed waiter.
        waiter_id: AiSubscriptionWaiterId,
        /// Closed run.
        run_id: crate::AiRunId,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProtectedWaitRequest {
    format_version: u32,
    descriptor: AiToolDescriptor,
    disclosure_schema: AiDisclosureSchema,
    variables: Value,
    condition: Option<AiGraphqlSubscriptionCondition>,
    scope: AiScope,
    correlation_id: String,
    result_egress_route: Value,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
    provider_turns: u32,
    total_tool_calls: u32,
    provider_result: Value,
    pending_continuation: ModelContinuation,
    replay_tool_transfers: Vec<AiEgressManifest>,
    source_id: String,
    source_registration_fingerprint: String,
    capability_fingerprint: String,
    plan_fingerprint: String,
    /// The resolved subscription of a broker-routed wait (`formatVersion`
    /// 2). A direct wait (`formatVersion` 1) has none: its provider call is
    /// the subscription.
    #[serde(default)]
    resolved_call: Option<ProtectedResolvedCall>,
}

/// The resolved identity and closed plan of one broker-routed wait. The
/// provider's own call, in the protected provider result, is the broker
/// execute call the wait answers.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProtectedResolvedCall {
    tool_id: String,
    tool_fingerprint: String,
    provider_argument_hash: String,
    rule_fingerprint: String,
    plan: Value,
    broker_run: ProtectedBrokerRun,
}

/// The broker run binding a broker-routed wait was admitted for. Every
/// claim, delivery and resumption re-runs broker admission for this exact
/// run, which must be the waiter's own registering run and attempt.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProtectedBrokerRun {
    session_id: Uuid,
    run_id: Uuid,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_kind: crate::ProviderKind,
    provider_session_fingerprint: String,
}

impl ProtectedBrokerRun {
    fn from_binding(run: &crate::AiCapabilityRunBinding) -> Self {
        Self {
            session_id: run.session_id.0,
            run_id: run.run_id.0,
            attempt_id: run.attempt_id,
            lease_generation: run.lease_generation,
            provider_kind: run.provider_kind.clone(),
            provider_session_fingerprint: run.provider_session_fingerprint.clone(),
        }
    }

    /// The stored binding, proven to be the waiter's registering run.
    fn binding(
        &self,
        waiter: &AiSubscriptionWaiterRecord,
    ) -> Result<crate::AiCapabilityRunBinding, AiError> {
        if self.session_id != waiter.session_id
            || self.run_id != waiter.run_id
            || self.attempt_id != waiter.source_attempt_id
            || self.lease_generation != waiter.source_lease_generation
            || !valid_fingerprint(&self.provider_session_fingerprint)
        {
            return Err(AiError::Conflict);
        }
        Ok(crate::AiCapabilityRunBinding {
            session_id: AiSessionId(self.session_id),
            run_id: crate::AiRunId(self.run_id),
            attempt_id: self.attempt_id,
            lease_generation: self.lease_generation,
            provider_kind: self.provider_kind.clone(),
            provider_session_fingerprint: self.provider_session_fingerprint.clone(),
        })
    }
}

struct OpenedWait {
    waiter: AiSubscriptionWaiterRecord,
    principal_reference: PrincipalReference,
    descriptor: AiToolDescriptor,
    disclosure_schema: AiDisclosureSchema,
    condition: Option<AiGraphqlSubscriptionCondition>,
    request: ToolGraphqlRequest,
    route: AiToolResultEgressRoute,
    continuation: ModelContinuation,
    replay_transfers: Vec<AiEgressManifest>,
    provider_kind: String,
    provider_model: String,
    budget_reservation_id: Uuid,
    provider_call_id: String,
    tool_id: String,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
    provider_turns: u32,
    total_tool_calls: u32,
    position: AiSubscriptionReplayPosition,
    resolved_call: Option<ProtectedResolvedCall>,
}

#[derive(Clone)]
struct PreparedWaitAdoption {
    id: Uuid,
    outcome_kind: String,
    source_event_fingerprint: Option<String>,
    cursor_fingerprint: String,
    protected_cursor: Value,
    events_examined: i64,
    outcome_fingerprint: String,
    protected_outcome: Value,
    checkpoint_fingerprint: String,
    protected_checkpoint: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProtectedProviderResult {
    format_version: u32,
    session_id: Uuid,
    run_id: Uuid,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_kind: crate::ProviderKind,
    provider_model: String,
    #[serde(default)]
    reasoning_effort: crate::ModelReasoningEffort,
    events: Vec<crate::ProviderEvent>,
    usage: crate::AiBudgetAmounts,
    cached_input_tokens: u64,
    builtin_usage: crate::AiProviderBuiltinUsage,
    provider_response_id: Option<String>,
    budget_reservation_id: Uuid,
    previous_response_id: Option<String>,
    tool_calls: Vec<ProtectedProviderToolCall>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProtectedProviderToolCall {
    call_id: String,
    tool_id: String,
    provider_name: String,
    tool_fingerprint: String,
    arguments: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProtectedWaitOutcome {
    format_version: u32,
    pub(crate) waiter_id: AiSubscriptionWaiterId,
    outcome_kind: String,
    source_event_fingerprint: Option<String>,
    source_event: Option<Value>,
    pub(crate) output: Value,
    pub(crate) egress_manifest: AiEgressManifest,
    egress_decision_id: crate::AiEgressDecisionId,
    pending_continuation: ModelContinuation,
    replay_tool_transfers: Vec<AiEgressManifest>,
    pub(crate) provider_call_id: String,
    pub(crate) tool_id: String,
    provider_turns: u32,
    total_tool_calls: u32,
}

/// Routes subscription-adoption checkpoints to the durable waiter service and
/// every other checkpoint to the existing canonical adopter.
pub struct AiSubscriptionCheckpointAdopter {
    waits: Arc<OrmAiSubscriptionWaitService>,
    fallback: Arc<dyn crate::AiAgentCheckpointAdopter>,
}

impl AiSubscriptionCheckpointAdopter {
    /// Creates the single coordinator adopter used when durable waits are enabled.
    pub fn new(
        waits: Arc<OrmAiSubscriptionWaitService>,
        fallback: Arc<dyn crate::AiAgentCheckpointAdopter>,
    ) -> Self {
        Self { waits, fallback }
    }
}

/// Extends the classified-mutation coordinator with the same durable
/// subscription adoption state machine used by the read-only coordinator.
///
/// Supervised and automatic mutation checkpoints remain owned by the supplied
/// canonical fallback. Only `subscription_wait_adopted` checkpoints are opened
/// and consumed by the waiter service, so resumption cannot bypass the
/// coordinator's ordinary mutation classification.
pub struct AiSupervisedSubscriptionCheckpointControl {
    waits: Arc<OrmAiSubscriptionWaitService>,
    fallback: Arc<dyn crate::AiAgentSupervisedCheckpointControl>,
}

impl AiSupervisedSubscriptionCheckpointControl {
    /// Creates the single classified-checkpoint control used when durable
    /// subscription waits are enabled for a supervised coordinator.
    pub fn new(
        waits: Arc<OrmAiSubscriptionWaitService>,
        fallback: Arc<dyn crate::AiAgentSupervisedCheckpointControl>,
    ) -> Self {
        Self { waits, fallback }
    }
}

/// Generated-ORM durable subscription-wait service.
///
/// Registration captures replay position before atomically ending the active
/// run attempt. The run keeps no worker/provider/coordinator lease while the
/// separately fenced waiter worker is active.
pub struct OrmAiSubscriptionWaitService {
    run_service: OrmAiRunService,
    runtime: Arc<crate::AiRuntime>,
    sources: Arc<AiReplayableSubscriptionSourceRegistry>,
    rule_service: Arc<dyn AiRulePolicyService>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
    capability_broker: Option<Arc<crate::AiCapabilityDiscoveryBroker>>,
    clock: Arc<dyn Clock>,
    limits: AiSubscriptionWaitLimits,
    failure_episode_state: Mutex<BTreeMap<Uuid, WaiterFailureState>>,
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

    fn failure_kind_changed(&self, waiter_id: Uuid, audit_action: &'static str) -> bool {
        let bit = failure_kind_bit(audit_action);
        let guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&waiter_id)
            .is_some_and(|state| state.audited_kinds & bit == 0)
    }

    fn record_failure_warning(&self, waiter_id: Uuid, now_unix: i64, audit_action: &'static str) {
        let bit = failure_kind_bit(audit_action);
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.last_warned_at = now_unix;
            state.audited_kinds |= bit;
            return;
        }
        if guard.len() >= MAXIMUM_TRACKED_FAILURE_STATES
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, state)| state.last_warned_at)
                .map(|(id, _)| *id)
        {
            guard.remove(&oldest_id);
        }
        guard.insert(
            waiter_id,
            WaiterFailureState {
                last_warned_at: now_unix,
                audited_kinds: bit,
            },
        );
    }

    fn should_warn_repeat_failure(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
        previous_rotation_stamp: Option<i64>,
        audit_action: &'static str,
    ) -> bool {
        let bit = failure_kind_bit(audit_action);
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.audited_kinds |= bit;
            if now_unix.saturating_sub(state.last_warned_at) >= REPEAT_FAILURE_WARN_COOLDOWN_SECONDS
            {
                state.last_warned_at = now_unix;
                return true;
            }
            return false;
        }
        let should_warn = previous_rotation_stamp.is_none_or(|previous| {
            now_unix.saturating_sub(previous) >= REPEAT_FAILURE_WARN_COOLDOWN_SECONDS
        });
        if guard.len() >= MAXIMUM_TRACKED_FAILURE_STATES
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, state)| state.last_warned_at)
                .map(|(id, _)| *id)
        {
            guard.remove(&oldest_id);
        }
        let anchor = if should_warn {
            now_unix
        } else {
            previous_rotation_stamp.unwrap_or(now_unix)
        };
        guard.insert(
            waiter_id,
            WaiterFailureState {
                last_warned_at: anchor,
                audited_kinds: bit,
            },
        );
        should_warn
    }

    fn clear_failure_episode(&self, waiter_id: Uuid) {
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&waiter_id);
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

    /// Compiles, freshly authorizes and durably suspends one exact provider
    /// subscription-capability call.
    ///
    /// Exactly one subscription call must be present in the completed provider
    /// turn. The compiled document/variables/selection/condition are protected;
    /// only fixed hashes and logical IDs remain in safe columns. A semantic
    /// ReplayThenLive descriptor without a matching source registration fails
    /// closed.
    ///
    /// # Errors
    ///
    /// Returns an error for stale capability/source/schema/lease/rule/session
    /// bindings, denied current principal/access/tool/source authorization,
    /// unavailable protection, unsafe cursor capture or persistence conflict.
    pub async fn register_wait(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiSubscriptionWaitRegistrationContext,
    ) -> Result<AiRegisteredSubscriptionWait, AiError> {
        if lease.state() != AiRunState::Running
            || provider_result.session_id() != lease.session_id()
            || provider_result.run_id() != lease.run_id()
            || provider_result.attempt_id() != lease.attempt_id()
            || provider_result.lease_generation() != lease.lease_generation()
            || provider_result.tool_calls().len() != 1
            || context.rules.rules().target_scope() != &context.scope
            || context.rule_usage.validate(&context.rules).is_err()
        {
            return Err(AiError::Conflict);
        }
        context.result_egress_route.validate()?;
        let provider_call = &provider_result.tool_calls()[0];
        // The provider-facing call and the subscription it resolves to. For
        // a direct call they are the same; a broker execute is resolved
        // through the attached delivery and is classified, rule-checked,
        // compiled and authorized as the resolved subscription only.
        let (resolved, broker_run) =
            Box::pin(self.resolve_registration_call(lease, provider_result, &context)).await?;
        let compiled = if broker_run.is_some() {
            let delivery = context.delivery.as_ref().ok_or(AiError::Forbidden)?;
            let ceiling = self
                .runtime
                .effective_changed_where_ceiling(delivery.session().changed_where_ceiling());
            self.runtime
                .tool_catalog()
                .compile_subscription_capability_with_changed_where_ceiling(
                    &resolved.tool_id,
                    &resolved.tool_fingerprint,
                    resolved.arguments.clone(),
                    ceiling,
                )?
        } else {
            self.runtime
                .tool_catalog()
                .compile_subscription_capability(
                    &resolved.tool_id,
                    &resolved.tool_fingerprint,
                    resolved.arguments.clone(),
                )?
        };
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if descriptor.operation_kind != AiToolOperationKind::Subscription
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.id != resolved.tool_id
            || capability_fingerprint != resolved.tool_fingerprint
            || !valid_fingerprint(&plan_fingerprint)
            || maximum_events == 0
            || timeout_seconds == 0
        {
            return Err(AiError::Forbidden);
        }
        let resolved_source = self.sources.resolve_compiled(&descriptor)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let semantic = contract
            .semantic_operation()
            .cloned()
            .ok_or(AiError::Forbidden)?;
        let waiter_id = AiSubscriptionWaiterId::new();
        let tool_call_id = AiToolCallId::new();
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract: contract.clone(),
            variables: variables.clone(),
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: provider_result.budget_reservation_id().0.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(lease.principal_reference(), &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), lease.principal_reference())?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        self.authorize_session(
            preauthorization.principal(),
            &session,
            lease,
            &context.scope,
        )
        .await?;
        let admitted = self
            .authorize_rules(
                preauthorization.principal(),
                &context.scope,
                context.rules.rules().fingerprint(),
                context.rule_usage,
                &capability_fingerprint,
            )
            .await?;
        // The provider called the broker execute definition, so the turn's
        // rules must also admit it as an approval-free read, as the
        // coordinators require of every offered broker definition. This is
        // in addition to the classification of the resolved subscription
        // above, never instead of it.
        if resolved.is_brokered()
            && admitted.rules().constrain_tool(
                &resolved.provider_tool_fingerprint,
                ToolMaturity::ReadOnly,
                crate::AiApprovalRule::None,
            ) != Some(crate::AiApprovalRule::None)
        {
            return Err(AiError::Forbidden);
        }
        let protection_policy = self
            .current_protection_policy(preauthorization.principal(), &context.scope)
            .await?;
        let position = resolved_source
            .source
            .capture_position(preauthorization.principal(), &request)
            .await
            .map_err(map_source)?;
        if !position.has_valid_fingerprint() {
            return Err(AiError::PersistenceFailed);
        }
        let now = canonical_second(self.clock.now());
        let expires_at = now
            .checked_add(Duration::seconds(i64::from(timeout_seconds)))
            .ok_or(AiError::PersistenceFailed)?;
        let principal_reference = serde_json::to_value(lease.principal_reference())
            .map_err(|_| AiError::PersistenceFailed)?;
        let principal_reference_fingerprint = canonical_json_hash(&principal_reference)?;
        let variables_fingerprint = canonical_json_hash(&variables)?;
        let condition_value =
            serde_json::to_value(&condition).map_err(|_| AiError::PersistenceFailed)?;
        let condition_fingerprint = canonical_json_hash(&condition_value)?;
        let provider_result_value = provider_result.checkpoint_value();
        let continuation = provider_result.next_continuation()?;
        let mut protected_request_plaintext = json!({
            "formatVersion": 1,
            "descriptor": descriptor,
            "disclosureSchema": disclosure_schema,
            "variables": variables,
            "condition": condition,
            "scope": context.scope,
            "correlationId": context.correlation_id,
            "resultEgressRoute": context.result_egress_route.checkpoint_value(),
            "ruleFingerprint": context.rules.rules().fingerprint(),
            "ruleUsage": context.rule_usage,
            "providerTurns": context.provider_turns,
            "totalToolCalls": context.total_tool_calls,
            "providerResult": provider_result_value,
            "pendingContinuation": continuation,
            "replayToolTransfers": provider_result.replay_tool_transfers(),
            "sourceId": resolved_source.descriptor.source_id(),
            "sourceRegistrationFingerprint": resolved_source.descriptor.fingerprint(),
            "capabilityFingerprint": capability_fingerprint,
            "planFingerprint": plan_fingerprint,
        });
        if resolved.is_brokered() {
            let object = protected_request_plaintext
                .as_object_mut()
                .ok_or(AiError::PersistenceFailed)?;
            object.insert("formatVersion".to_owned(), json!(2));
            object.insert(
                "resolvedCall".to_owned(),
                serde_json::to_value(ProtectedResolvedCall {
                    tool_id: resolved.tool_id.as_str().to_owned(),
                    tool_fingerprint: resolved.tool_fingerprint.clone(),
                    provider_argument_hash: resolved.provider_argument_hash.clone(),
                    rule_fingerprint: resolved.rule_fingerprint.clone().ok_or(AiError::Conflict)?,
                    plan: resolved.arguments.clone(),
                    broker_run: broker_run
                        .as_ref()
                        .map(ProtectedBrokerRun::from_binding)
                        .ok_or(AiError::Conflict)?,
                })
                .map_err(|_| AiError::PersistenceFailed)?,
            );
        }
        enforce_size(
            &protected_request_plaintext,
            self.limits.maximum_protected_request_bytes,
        )?;
        let protected_request_fingerprint = canonical_json_hash(&protected_request_plaintext)?;
        let protected_request = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter_id.0,
                    "protected_request",
                    &record_scope(&session),
                ),
                protected_request_plaintext,
            )
            .await?;
        let protected_cursor = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter_id.0,
                    "protected_cursor",
                    &record_scope(&session),
                ),
                serde_json::to_value(&position).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let protected_arguments = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_tool_calls",
                    tool_call_id.0,
                    "protected_arguments",
                    &record_scope(&session),
                ),
                // The provider's own arguments for a direct call; for a
                // broker-routed one, the brokered-call evidence around the
                // resolved plan, exactly as for a brokered mutation.
                resolved.protected_arguments()?,
            )
            .await?;
        let source_checkpoint_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
        let source_checkpoint =
            AiRunCheckpointRecord::find_by_id(self.custody_database(), &source_checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        if source_checkpoint.run_id != lease.run_id().0
            || source_checkpoint.attempt_id != lease.attempt_id()
            || source_checkpoint.lease_generation != lease.lease_generation()
            || source_checkpoint.checkpoint_kind != "provider_turn_persisted"
            || source_checkpoint.provider_response_id
                != provider_result.provider_response_id().map(str::to_owned)
            || source_checkpoint.budget_reservation_id
                != Some(provider_result.budget_reservation_id().0)
            || !valid_fingerprint(&source_checkpoint.checkpoint_hash)
        {
            return Err(AiError::Conflict);
        }
        let parked_checkpoint_id = Uuid::new_v4();
        let parked_checkpoint_plaintext = json!({
            "formatVersion": 1,
            "kind": "subscription_wait_parked",
            "sourceCheckpointId": source_checkpoint.id,
            "sourceCheckpointFingerprint": source_checkpoint.checkpoint_hash,
            "waiterId": waiter_id.0,
            "toolCallId": tool_call_id.0,
            "protectedRequestFingerprint": protected_request_fingerprint,
            "cursorFingerprint": position.fingerprint(),
            "capabilityFingerprint": capability_fingerprint,
            "planFingerprint": plan_fingerprint,
        });
        let protected_parked_checkpoint = self
            .protect(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    parked_checkpoint_id,
                    "protected_state",
                    &record_scope(&session),
                ),
                parked_checkpoint_plaintext,
            )
            .await?;
        let parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            parked_checkpoint_id,
            "subscription_wait_parked",
            provider_result.provider_kind().as_str(),
            provider_result.provider_model(),
            provider_result.provider_response_id(),
            provider_result.budget_reservation_id().0,
            &protected_parked_checkpoint,
        )?;

        let current = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        self.ensure_fresh(&current, lease.principal_reference())?;
        self.authorize_session(&current, &session, lease, &record_scope(&session))
            .await?;
        self.authorize_rules(
            &current,
            &record_scope(&session),
            context.rules.rules().fingerprint(),
            context.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let current_policy = self
            .current_protection_policy(&current, &record_scope(&session))
            .await?;
        if current_policy != protection_policy {
            return Err(AiError::ReauthorizationFailed);
        }
        let compiled_descriptor_fingerprint = descriptor.fingerprint.clone();
        let mut waiter_binding = json!({
            "format": "graphql-orm-ai/subscription-waiter/v1",
            "id": waiter_id.0,
            "runId": lease.run_id().0,
            "sessionId": lease.session_id().0,
            "toolCallId": tool_call_id.0,
            "sourceAttemptId": lease.attempt_id(),
            "sourceLeaseGeneration": lease.lease_generation(),
            "sourceCheckpointId": source_checkpoint.id,
            "sourceCheckpointFingerprint": source_checkpoint.checkpoint_hash,
            "parkedCheckpointId": parked_checkpoint_id,
            "parkedCheckpointFingerprint": parked_checkpoint_fingerprint,
            "principalReferenceFingerprint": principal_reference_fingerprint,
            "scopeKey": ai_scope_key(&record_scope(&session)),
            "targetId": contract.target_id.as_str(),
            "sourceRegistrationFingerprint": resolved_source.descriptor.fingerprint(),
            "semanticCatalogFingerprint": semantic.catalog_fingerprint(),
            "operationFingerprint": semantic.operation_fingerprint(),
            "schemaFingerprint": contract.schema_fingerprint,
            "capabilityFingerprint": capability_fingerprint,
            "planFingerprint": plan_fingerprint,
            "compiledDescriptorFingerprint": compiled_descriptor_fingerprint,
            "variablesFingerprint": variables_fingerprint,
            "conditionFingerprint": condition_fingerprint,
            "cursorFingerprint": position.fingerprint(),
            "expiresAt": expires_at.unix_timestamp(),
            "maximumEvents": maximum_events,
        });
        if resolved.is_brokered() {
            let object = waiter_binding
                .as_object_mut()
                .ok_or(AiError::PersistenceFailed)?;
            object.insert(
                "format".to_owned(),
                json!("graphql-orm-ai/subscription-waiter/v2"),
            );
            object.insert(
                "providerToolId".to_owned(),
                json!(resolved.provider_tool_id.as_str()),
            );
            object.insert(
                "providerToolFingerprint".to_owned(),
                json!(resolved.provider_tool_fingerprint),
            );
            object.insert(
                "providerArgumentHash".to_owned(),
                json!(resolved.provider_argument_hash),
            );
        }
        let waiter_fingerprint = canonical_json_hash(&waiter_binding)?;
        let (provider_tool_id, provider_tool_fingerprint) = resolved.provider_columns();
        let prepared = PreparedWaitRegistration {
            waiter_id: waiter_id.0,
            tool_call_id: tool_call_id.0,
            source_id: resolved_source.descriptor.source_id().to_owned(),
            source_registration_fingerprint: resolved_source.descriptor.fingerprint().to_owned(),
            principal_reference,
            principal_reference_fingerprint,
            source_checkpoint_id: source_checkpoint.id,
            source_checkpoint_fingerprint: source_checkpoint.checkpoint_hash.clone(),
            parked_checkpoint_id,
            parked_checkpoint_fingerprint,
            protected_parked_checkpoint,
            scope: record_scope(&session),
            target_id: contract.target_id.as_str().to_owned(),
            semantic_catalog_fingerprint: semantic.catalog_fingerprint().to_owned(),
            operation_fingerprint: semantic.operation_fingerprint().to_owned(),
            target_schema_fingerprint: contract.schema_fingerprint,
            capability_fingerprint,
            plan_fingerprint,
            compiled_descriptor_fingerprint,
            operation_name: contract.operation_name,
            operation_document_hash: contract.document_hash,
            result_projection_fingerprint: contract.result_projection_fingerprint,
            disclosure_schema_fingerprint: contract.disclosure_schema_fingerprint,
            variables_fingerprint,
            condition_fingerprint,
            waiter_fingerprint: waiter_fingerprint.clone(),
            protected_request,
            cursor_fingerprint: position.fingerprint().to_owned(),
            protected_cursor,
            maximum_events: i64::from(maximum_events),
            expires_at: expires_at.unix_timestamp(),
            provider_call_key: provider_call_key(lease, provider_call.call_id()),
            provider_call_id: provider_call.call_id().to_owned(),
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            provider_model: provider_result.provider_model().to_owned(),
            provider_response_id: provider_result.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider_result.budget_reservation_id().0,
            tool_id: resolved.tool_id.as_str().to_owned(),
            tool_fingerprint: resolved.tool_fingerprint.clone(),
            provider_tool_id,
            provider_tool_fingerprint,
            protected_arguments,
            argument_hash: canonical_json_hash(&resolved.arguments)?,
            correlation_id: request.invocation.correlation_id,
            causation_id: request.invocation.causation_id,
            authorization_policy_version: preauthorization.policy_version().to_owned(),
            authorization_state_digest: preauthorization.authorization_state_digest().to_owned(),
            provider_turn_index: i64::from(
                context
                    .provider_turns
                    .checked_sub(1)
                    .ok_or(AiError::Conflict)?,
            ),
            tool_step_index: i64::from(
                context
                    .provider_turns
                    .checked_sub(1)
                    .and_then(|turn| turn.checked_mul(64))
                    .ok_or(AiError::Conflict)?,
            ),
            expected_owner_principal_kind: session.owner_principal_kind,
            expected_owner_subject: session.owner_subject,
        };
        let parked_provider_session = if provider_result.provider_session_claim().is_some() {
            let service = self
                .provider_session_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)?
                .clone();
            let identity = crate::AiProviderSessionWaitIdentity::subscription(waiter_id.0)?;
            let request = provider_result.provider_session_wait_park_request(
                lease,
                identity,
                source_checkpoint.id,
                source_checkpoint.checkpoint_hash.clone(),
            )?;
            let parked = match service.park_for_wait(lease, request.clone()).await {
                Ok(parked) => parked,
                Err(error) => {
                    let _ = service
                        .require_wait_handoff_cleanup(
                            &request,
                            "provider_session_subscription_park_failed",
                        )
                        .await;
                    return Err(error);
                }
            };
            Some((service, parked))
        } else {
            None
        };
        if let Err(error) = self.persist_registration(lease, prepared, now).await {
            if let Some((service, parked)) = &parked_provider_session {
                let _ = service
                    .require_parked_wait_cleanup(
                        parked,
                        "provider_session_subscription_registration_failed",
                    )
                    .await;
            }
            return Err(error);
        }
        if let Some((service, parked)) = parked_provider_session {
            // The durable waiter graph is authoritative after registration.
            // Confirmation is idempotent, and provider-session maintenance
            // converges an indeterminate response from the same graph. Never
            // return an ordinary registration error after the run lease was
            // released, because that could replay the provider tool request.
            let _ = service.confirm_parked_wait(&parked).await;
        }
        Ok(AiRegisteredSubscriptionWait {
            waiter_id,
            tool_call_id,
            run_id: lease.run_id(),
            expires_at,
            waiter_fingerprint,
        })
    }

    /// Claims one eligible waiter through its own short-lived worker fence.
    /// This never acquires a run, coordinator or provider lease.
    ///
    /// Each candidate is validated, quarantined, or claimed in its own
    /// state-machine transaction so a failing quarantine hook on one waiter
    /// rolls back atomically without aborting other candidates. All waiting
    /// and expired-claimed candidates share one unified ordering by
    /// `(updated_at, row_version, id)` (with freshly timed-out waiting rows
    /// prioritized once their `expires_at` elapses) so rotated waiters cannot
    /// be starved behind busy healthy queues and timeouts remain bounded.
    ///
    /// On an unowned `waiting` row, `claim_expires_at` stores the non-drifting
    /// rotation timestamp (`now`, never a live claim lease) and is cleared on
    /// claim, release, quarantine, adoption, or cancellation. A durable audit
    /// row (`ai.subscription_wait.claim_quarantine_failed` or
    /// `ai.subscription_wait.claim_candidate_failed`) is written when a waiter
    /// first transitions into the rotated failing state. Mid-episode
    /// failure-kind transitions are additionally audited on a best-effort,
    /// per-service-instance basis using an in-memory map capped at
    /// `MAXIMUM_TRACKED_FAILURE_STATES` (1,024 waiters), writing at most one
    /// durable audit row per distinct failure kind per episode on a given
    /// service instance (preventing unbounded audit growth if a waiter
    /// oscillates between failure kinds); kind transitions observed across
    /// separate worker processes, restarts, or after state eviction are not
    /// re-audited. Repeat failures of an already-audited kind rotate
    /// `row_version` without inserting additional audit rows and rate-limit
    /// `tracing::warn!` to at most once per
    /// `REPEAT_FAILURE_WARN_COOLDOWN_SECONDS` (60 s) per waiter. Per-pass
    /// failure-rotation work is bounded directly by
    /// `self.limits.maximum_candidate_scan()`. Successful claim-time quarantine
    /// records `ai.subscription_wait.claim_quarantined`.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe worker ID, a closed recovery epoch, or
    /// when no candidate could be claimed and at least one candidate failed.
    pub async fn claim_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<Option<AiSubscriptionWaitClaim>, AiError> {
        let worker_id = worker_id.into();
        crate::orm_runs::validate_worker_id(&worker_id)?;
        let now = canonical_second(self.clock.now());
        let claim_expires_at = now
            .checked_add(self.limits.claim_ttl)
            .ok_or(AiError::PersistenceFailed)?;
        let candidates = retry_transaction(self.limits.maximum_transaction_retries, || {
            self.load_claim_candidates(now)
        })
        .await
        .map_err(map_transaction)?;
        let mut last_error = None;
        for candidate in candidates {
            let attempt_state = Arc::new(Mutex::new(WaiterClaimAttemptState {
                observed_version: candidate.row_version,
                observed_state: candidate.state.clone(),
                attempted_quarantine: false,
            }));
            let mut failed = None;
            for retry in 0..=self.limits.maximum_transaction_retries {
                {
                    let mut state = attempt_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.attempted_quarantine = false;
                }
                match crate::orm_support::heap_future(|| {
                    self.claim_candidate_once(
                        worker_id.clone(),
                        candidate.id,
                        now,
                        claim_expires_at,
                        attempt_state.clone(),
                    )
                })
                .await
                {
                    Ok(Some(claim)) => {
                        self.clear_failure_episode(candidate.id);
                        return Ok(Some(claim));
                    }
                    Ok(None) => {
                        self.clear_failure_episode(candidate.id);
                        break;
                    }
                    Err(TransactionError::Retryable(_))
                        if retry < self.limits.maximum_transaction_retries =>
                    {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => {
                        let mapped = map_transaction(error);
                        if matches!(mapped, AiError::RuntimeNotReady) {
                            return Err(AiError::RuntimeNotReady);
                        }
                        failed = Some(mapped);
                        break;
                    }
                }
            }
            if let Some(error) = failed {
                let (observed_version, observed_state, attempted_quarantine) = {
                    let state = attempt_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (
                        state.observed_version,
                        state.observed_state.clone(),
                        state.attempted_quarantine,
                    )
                };
                let (audit_action, reason_code, tracing_code) = if attempted_quarantine {
                    (
                        "ai.subscription_wait.claim_quarantine_failed",
                        "subscription_wait_quarantine_failed",
                        "subscription_wait_quarantine_failed",
                    )
                } else {
                    (
                        "ai.subscription_wait.claim_candidate_failed",
                        "subscription_wait_claim_failed",
                        "subscription_wait_claim_candidate_skipped",
                    )
                };
                let audit_on_kind_change = self.failure_kind_changed(candidate.id, audit_action);
                let record = FailedWaiterCandidate {
                    waiter_id: candidate.id,
                    run_id: candidate.run_id,
                    observed_version,
                    observed_state,
                    worker_id: worker_id.clone(),
                    now,
                    audit_action,
                    reason_code,
                    audit_on_kind_change,
                };
                match crate::orm_support::heap_future(|| {
                    self.record_candidate_failure_and_rotate(record)
                })
                .await
                {
                    Ok(CandidateFailureRecordOutcome::RecordedFailureTransition) => {
                        self.record_failure_warning(
                            candidate.id,
                            now.unix_timestamp(),
                            audit_action,
                        );
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = tracing_code,
                            "AI subscription-wait claim candidate failed and was rotated"
                        );
                        last_error = Some(error);
                    }
                    Ok(CandidateFailureRecordOutcome::RotatedRepeatFailure {
                        previous_rotation_stamp,
                    }) => {
                        let log_warning = self.should_warn_repeat_failure(
                            candidate.id,
                            now.unix_timestamp(),
                            previous_rotation_stamp,
                            audit_action,
                        );
                        if log_warning {
                            tracing::warn!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = tracing_code,
                                "AI subscription-wait claim candidate failed repeatedly and was rotated"
                            );
                        } else {
                            tracing::debug!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = tracing_code,
                                "AI subscription-wait claim candidate failed repeatedly within warning cooldown"
                            );
                        }
                        last_error = Some(error);
                    }
                    Ok(CandidateFailureRecordOutcome::AlreadyProgressed) => {
                        self.clear_failure_episode(candidate.id);
                    }
                    Err(AiError::RuntimeNotReady) => return Err(AiError::RuntimeNotReady),
                    Err(record_error) => {
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = "subscription_wait_claim_progress_stamp_failed",
                            "AI subscription-wait claim failure could not be recorded"
                        );
                        last_error = Some(record_error);
                    }
                }
            }
        }
        match last_error {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "candidate loading preserves the original ORM failure for retry classification"
    )]
    async fn load_claim_candidates(
        &self,
        now: OffsetDateTime,
    ) -> Result<Vec<AiSubscriptionWaiterRecord>, TransactionError> {
        let maximum_scan = self.limits.maximum_candidate_scan;
        let now_unix = now.unix_timestamp();
        self.custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let maximum = i64::try_from(maximum_scan)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let mut candidates = Vec::new();
                    let mut filters = vec![
                        // Unrotated waiting rows (`claim_expires_at IS NULL`).
                        AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        // Previously rotated waiting rows (`claim_expires_at` holds the
                        // non-drifting rotation stamp) are always sampled alongside
                        // unrotated rows so busy queues cannot starve retries.
                        AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(false),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    ];
                    if let Ok(now_i32) = i32::try_from(now_unix) {
                        // Timed-out waiting rows (uses idx_graphql_orm_ai_subscription_waiters_expiry)
                        // so timeouts cannot be starved behind non-expired waiters.
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            expires_at: Some(IntFilter {
                                lte: Some(now_i32),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                lte: Some(now_i32),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    } else {
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    }
                    for filter in filters {
                        let mut rows = tx
                            .query::<AiSubscriptionWaiterRecord>()
                            .filter(filter)
                            .default_order()
                            .internal_limit(maximum)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        candidates.append(&mut rows);
                    }
                    candidates.retain(|waiter| {
                        waiter.state == "waiting"
                            || (waiter.state == "claimed"
                                && !waiter
                                    .claim_expires_at
                                    .is_some_and(|expires| expires > now_unix))
                    });
                    let mut seen = BTreeSet::new();
                    candidates.retain(|waiter| seen.insert(waiter.id));
                    candidates.sort_by_key(|waiter| candidate_sort_key(waiter, now_unix));
                    candidates.truncate(maximum_scan);
                    Ok(candidates)
                })
            })
            .await
    }

    #[allow(
        clippy::result_large_err,
        reason = "per-candidate claiming preserves the original ORM failure for retry classification"
    )]
    async fn claim_candidate_once(
        &self,
        worker_id: String,
        waiter_id: Uuid,
        now: OffsetDateTime,
        claim_expires_at: OffsetDateTime,
        attempt_state: Arc<Mutex<WaiterClaimAttemptState>>,
    ) -> Result<Option<AiSubscriptionWaitClaim>, TransactionError> {
        let now_unix = now.unix_timestamp();
        self.custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let Some(waiter) = tx
                        .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(None);
                    };
                    if !matches!(waiter.state.as_str(), "waiting" | "claimed") {
                        return Ok(None);
                    }
                    if waiter.state == "claimed"
                        && waiter
                            .claim_expires_at
                            .is_some_and(|expires| expires > now_unix)
                    {
                        return Ok(None);
                    }
                    {
                        let mut state = attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.observed_version = waiter.row_version;
                        state.observed_state = waiter.state.clone();
                        state.attempted_quarantine = false;
                    }
                    if waiter.events_examined < 0
                        || waiter.maximum_events <= 0
                        || waiter.events_examined > waiter.maximum_events
                        || waiter.claim_generation < 0
                        || waiter.claim_generation == i64::MAX
                        || waiter.protected_request.is_none()
                        || waiter.protected_cursor.is_none()
                    {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(tx, &waiter, None, &worker_id, now_unix)
                        })
                        .await?;
                        return Ok(None);
                    }
                    let Some(run) = tx
                        .find_by_id::<AiRunRecord>(&waiter.run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(tx, &waiter, None, &worker_id, now_unix)
                        })
                        .await?;
                        return Ok(None);
                    };
                    let Some(session) = tx
                        .find_by_id::<AiSessionRecord>(&waiter.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let Some(call) = tx
                        .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let adoptions = tx
                        .query::<AiSubscriptionWaitAdoptionRecord>()
                        .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                            waiter_id: Some(UuidFilter {
                                eq: Some(waiter.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if run.session_id != waiter.session_id
                        || run.state != AiRunState::WaitingSubscription.as_str()
                        || run.attempt_id.is_some()
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                        || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
                        || session.id != waiter.session_id
                        || session.state != "active"
                        || session.deleted_at.is_some()
                        || session.owner_principal_kind != waiter.owner_principal_kind
                        || session.owner_subject != waiter.owner_subject
                        || call.run_id != waiter.run_id
                        || call.state != "waiting_subscription"
                        || call.completed_at.is_some()
                        || !adoptions.is_empty()
                    {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    }
                    let generation = waiter
                        .claim_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let updated = tx
                        .compare_and_swap::<AiSubscriptionWaiterRecord>(
                            &waiter.id,
                            waiter.row_version,
                            waiter_exact_state(&waiter.state),
                            UpdateAiSubscriptionWaiterRecordInput {
                                state: Some("claimed".to_owned()),
                                claim_owner: Some(Some(worker_id.clone())),
                                claim_generation: Some(generation),
                                claim_expires_at: Some(Some(claim_expires_at.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let ConditionalUpdateOutcome::Updated(updated) = updated {
                        return Ok(Some(AiSubscriptionWaitClaim {
                            waiter_id: AiSubscriptionWaiterId(updated.id),
                            run_id: crate::AiRunId(updated.run_id),
                            claim_generation: updated.claim_generation,
                            claim_expires_at,
                            row_version: updated.row_version,
                            worker_id,
                        }));
                    }
                    Ok(None)
                })
            })
            .await
    }

    /// Rotates a failed candidate behind peers by bumping its `row_version` and
    /// `updated_at` and stamping `claim_expires_at` to `now` on the unowned
    /// `waiting` row (never a live claim lease). Writes a durable audit row on
    /// the first transition into the rotated failing state or when
    /// `failed.audit_on_kind_change` signals a best-effort, per-instance
    /// mid-episode failure-kind change (capped to at most one audit row per
    /// distinct failure kind per episode on a given service instance; kind
    /// changes across separate worker processes, restarts, or after in-memory
    /// state eviction are not re-audited). Repeat failures of an
    /// already-audited kind avoid inserting additional audit rows.
    async fn record_candidate_failure_and_rotate(
        &self,
        failed: FailedWaiterCandidate,
    ) -> Result<CandidateFailureRecordOutcome, AiError> {
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let failed = failed.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(current) = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&failed.waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        };
                        let now_unix = failed.now.unix_timestamp();
                        if current.row_version != failed.observed_version
                            || current.state != failed.observed_state
                            || (current.state == "claimed"
                                && current
                                    .claim_expires_at
                                    .is_some_and(|expires| expires > now_unix))
                        {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        }
                        let previous_rotation_stamp = (current.state == "waiting")
                            .then_some(current.claim_expires_at)
                            .flatten();
                        let should_audit =
                            previous_rotation_stamp.is_none() || failed.audit_on_kind_change;
                        let updated = tx
                            .compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &failed.waiter_id,
                                failed.observed_version,
                                waiter_exact_state(&failed.observed_state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(Some(now_unix)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        }
                        if should_audit {
                            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                actor_principal_kind: "ai_worker".to_owned(),
                                actor_subject: failed.worker_id,
                                action: failed.audit_action.to_owned(),
                                resource_kind: "ai_subscription_waiter".to_owned(),
                                resource_reference: failed.waiter_id.to_string(),
                                outcome: "failed".to_owned(),
                                reason_code: failed.reason_code.to_owned(),
                                correlation_id: failed.run_id.to_string(),
                                causation_id: Some(failed.waiter_id.to_string()),
                                policy_version: None,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            return Ok(CandidateFailureRecordOutcome::RecordedFailureTransition);
                        }
                        Ok(CandidateFailureRecordOutcome::RotatedRepeatFailure {
                            previous_rotation_stamp,
                        })
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    /// Processes at most one durable waiter through replay-then-live.
    ///
    /// One pass opens the replay source and consumes at most one item. The
    /// source timeout is strictly shorter than the waiter-worker claim, so a
    /// stream is always dropped before another worker can reclaim the row.
    /// The suspended run owns no run/coordinator/provider lease.
    ///
    /// # Errors
    ///
    /// Returns only safe service errors. Source unavailability releases the
    /// waiter for replay; retention reset is durably recovery-required.
    pub async fn process_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let Some(claim) = self.claim_next(worker_id).await? else {
            return Ok(AiSubscriptionWaitWorkerOutcome::Idle);
        };
        self.process_claim(claim).await
    }

    async fn process_claim(
        &self,
        claim: AiSubscriptionWaitClaim,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let opened = match self.open_claim(&claim).await {
            Ok(opened) => opened,
            Err(error) if refusal_close_reason(&error).is_some() => {
                return self.close_refused(&claim, error).await;
            }
            Err(error) => return Err(error),
        };
        if opened.waiter.expires_at <= self.clock.now().unix_timestamp() {
            return self.queue_timeout(&claim, &opened).await;
        }
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let resolved = self.sources.resolve_compiled(&opened.descriptor)?;
        let remaining_claim_seconds = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        if remaining_claim_seconds <= 0 {
            self.release_claim(&claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let open_timeout = std::time::Duration::from_secs(
            u64::try_from(remaining_claim_seconds).map_err(|_| AiError::Conflict)?,
        );
        let stream = tokio::time::timeout(
            open_timeout,
            resolved.source.open(
                &principal,
                AiReplayableSubscriptionOpenRequest::new(
                    opened.request.clone(),
                    opened.position.clone(),
                ),
            ),
        )
        .await;
        let mut stream = match stream {
            Err(_) => {
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Ok(stream)) => stream,
            Ok(Err(crate::AiSubscriptionSourceError::Authorization)) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(crate::AiSubscriptionSourceError::ResetRequired)) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(crate::AiSubscriptionSourceError::Unavailable)) => {
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Err(error)) if source_state_is_invalid(&error) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_source_state_invalid",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(error)) => return Err(map_source(error)),
        };
        let waiter_remaining = opened
            .waiter
            .expires_at
            .saturating_sub(self.clock.now().unix_timestamp());
        let claim_remaining = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        let item_seconds = waiter_remaining.min(claim_remaining);
        if item_seconds <= 0 {
            drop(stream);
            if waiter_remaining <= 0 {
                return self.queue_timeout(&claim, &opened).await;
            }
            self.release_claim(&claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(
                u64::try_from(item_seconds).map_err(|_| AiError::Conflict)?,
            ),
            stream.next(),
        )
        .await;
        let event = match next {
            Err(_) => {
                drop(stream);
                if self.clock.now().unix_timestamp() >= opened.waiter.expires_at {
                    return self.queue_timeout(&claim, &opened).await;
                }
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(None) | Ok(Some(Err(crate::AiSubscriptionSourceError::Unavailable))) => {
                self.release_claim(&claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::ResetRequired)))
            | Ok(Some(Err(crate::AiSubscriptionSourceError::ResetRequired))) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(crate::AiSubscriptionSourceError::Authorization))) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(error))) if source_state_is_invalid(&error) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_source_state_invalid",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(error))) => return Err(map_source(error)),
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::Event(event)))) => event,
        };
        drop(stream);
        let remaining = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp());
        let post_event_seconds = remaining / 2;
        if post_event_seconds <= 0 {
            self.release_claim(&claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let post_event = async {
            let principal = self
                .runtime
                .resolve_current_principal(&opened.principal_reference)
                .await?;
            self.ensure_fresh(&principal, &opened.principal_reference)?;
            let preauthorization = self
                .runtime
                .preauthorize_compiled_subscription(
                    &opened.principal_reference,
                    &opened.descriptor,
                    &opened.request,
                )
                .await?;
            self.ensure_fresh(preauthorization.principal(), &opened.principal_reference)?;
            let response = resolved
                .source
                .authorize_event(preauthorization.principal(), &opened.request, &event)
                .await;
            let response = match response {
                Ok(response) => response,
                Err(crate::AiSubscriptionSourceError::Authorization) => {
                    self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                        .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                Err(error) if source_state_is_invalid(&error) => {
                    self.close_claim(
                        &claim,
                        AiRunState::RecoveryRequired,
                        "subscription_source_state_invalid",
                    )
                    .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                Err(error) => return Err(OutcomeQueueError::Other(map_source(error))),
            };
            let validated = self.runtime.validate_compiled_subscription_event(
                &opened.descriptor,
                &opened.disclosure_schema,
                response,
                &preauthorization,
            )?;
            let model_output = validated.model_output();
            enforce_size(&model_output, self.limits.maximum_event_bytes)?;
            let matches = condition_matches(
                opened
                    .request
                    .contract
                    .semantic_operation()
                    .ok_or(AiError::Conflict)?
                    .field_name(),
                opened.condition.as_ref(),
                &validated.response().data,
            )?;
            let examined = opened
                .waiter
                .events_examined
                .checked_add(1)
                .ok_or(AiError::PersistenceFailed)?;
            if matches {
                self.queue_event_outcome(&claim, &opened, &event, validated)
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            if examined >= opened.waiter.maximum_events {
                self.queue_limit_outcome(
                    &claim,
                    &opened,
                    "event_limit",
                    Some(&event),
                    Some(&validated),
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            self.advance_cursor_and_release(&claim, &opened, &event)
                .await?;
            Ok::<_, OutcomeQueueError>(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            })
        };
        match tokio::time::timeout(
            std::time::Duration::from_secs(
                u64::try_from(post_event_seconds).map_err(|_| AiError::Conflict)?,
            ),
            post_event,
        )
        .await
        {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(OutcomeQueueError::AuditedEgressDenied)) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_egress_denied")
                    .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(OutcomeQueueError::Other(error))) if refusal_close_reason(&error).is_some() => {
                self.close_refused(&claim, error).await
            }
            Ok(Err(OutcomeQueueError::Other(
                AiError::InvalidInput(_)
                | AiError::ToolExecutionFailed
                | AiError::PersistenceFailed,
            ))) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_event_validation_failed",
                )
                .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(OutcomeQueueError::Other(error))) => Err(error),
            Err(_) => {
                self.close_claim(
                    &claim,
                    AiRunState::RecoveryRequired,
                    "subscription_claim_deadline_exceeded",
                )
                .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
        }
    }

    /// Queues the timeout outcome of one opened wait. A refusal from the
    /// delivery checks (a stale or replaced capability, revoked authority
    /// including broker policy, or an audited egress denial) closes the wait
    /// with its documented code instead of leaving the claim held until it
    /// expires.
    async fn queue_timeout(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        match self
            .queue_limit_outcome(claim, opened, "timeout", None, None)
            .await
        {
            Ok(()) => Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                waiter_id: claim.waiter_id,
                run_id: claim.run_id,
            }),
            Err(OutcomeQueueError::AuditedEgressDenied) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_egress_denied")
                    .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Err(OutcomeQueueError::Other(error)) => self.close_refused(claim, error).await,
        }
    }

    /// Closes a claimed wait for a delivery refusal: `capability_stale` for a
    /// removed or replaced capability and `subscription_authority_revoked` for
    /// revoked authority. Audited egress denials are closed explicitly by the
    /// egress decision boundary; any other error is returned unchanged.
    async fn close_refused(
        &self,
        claim: &AiSubscriptionWaitClaim,
        error: AiError,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let Some(reason) = refusal_close_reason(&error) else {
            return Err(error);
        };
        self.close_claim(claim, AiRunState::Failed, reason).await?;
        Ok(AiSubscriptionWaitWorkerOutcome::Closed {
            waiter_id: claim.waiter_id,
            run_id: claim.run_id,
        })
    }

    async fn release_claim(&self, claim: &AiSubscriptionWaitClaim) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    async fn advance_cursor_and_release(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        event: &AiReplayableSubscriptionEvent,
    ) -> Result<(), AiError> {
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let scope = AiScope {
            kind: opened.waiter.scope_kind.clone(),
            id: opened.waiter.scope_id.clone(),
            tenant_id: opened.waiter.tenant_id.clone(),
        };
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let cursor =
            serde_json::to_value(event.position()).map_err(|_| AiError::PersistenceFailed)?;
        let protected_cursor = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    claim.waiter_id.0,
                    "protected_cursor",
                    &scope,
                ),
                cursor,
            )
            .await?;
        let cursor_fingerprint = event.position().fingerprint().to_owned();
        let events_examined = opened
            .waiter
            .events_examined
            .checked_add(1)
            .ok_or(AiError::PersistenceFailed)?;
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            let cursor_fingerprint = cursor_fingerprint.clone();
            let protected_cursor = protected_cursor.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        if waiter.events_examined.checked_add(1) != Some(events_examined)
                            || events_examined >= waiter.maximum_events
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    cursor_fingerprint: Some(cursor_fingerprint),
                                    protected_cursor: Some(Some(protected_cursor)),
                                    events_examined: Some(events_examined),
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    async fn queue_event_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        event: &AiReplayableSubscriptionEvent,
        validated: crate::AiToolExecutionResult,
    ) -> Result<(), OutcomeQueueError> {
        let output = validated.model_output();
        let event_fingerprint = canonical_json_hash(&json!({
            "eventId": event.event_id(),
            "positionFingerprint": event.position().fingerprint(),
            "output": output,
        }))?;
        let source = AiDataSourceRef {
            kind: "application_subscription_event".to_owned(),
            reference: format!("v1:{}:{event_fingerprint}", claim.waiter_id.0),
            classification: validated.disclosure().maximum_classification,
            trust: AiSourceTrust::ResolverResult,
        };
        self.queue_outcome(
            claim,
            opened,
            "matched",
            output,
            Some(event),
            Some(event_fingerprint),
            source,
        )
        .await
    }

    async fn queue_limit_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        outcome_kind: &str,
        event: Option<&AiReplayableSubscriptionEvent>,
        validated_event: Option<&crate::AiToolExecutionResult>,
    ) -> Result<(), OutcomeQueueError> {
        let error_code = match outcome_kind {
            "timeout" => "AI_SUBSCRIPTION_WAIT_TIMEOUT",
            "event_limit" => "AI_SUBSCRIPTION_WAIT_EVENT_LIMIT",
            _ => return Err(AiError::Conflict.into()),
        };
        let source = AiDataSourceRef {
            kind: "subscription_wait_outcome".to_owned(),
            reference: format!("v1:{}:{outcome_kind}", claim.waiter_id.0),
            classification: validated_event.map_or(DataClassification::Public, |event| {
                event.disclosure().maximum_classification
            }),
            trust: AiSourceTrust::TrustedRuntime,
        };
        let source_event_fingerprint = match (event, validated_event) {
            (Some(event), Some(validated)) => Some(canonical_json_hash(&json!({
                "eventId": event.event_id(),
                "positionFingerprint": event.position().fingerprint(),
                "output": validated.model_output(),
            }))?),
            (None, None) => None,
            _ => return Err(AiError::Conflict.into()),
        };
        self.queue_outcome(
            claim,
            opened,
            outcome_kind,
            json!({"data": Value::Null, "errorCodes": [error_code]}),
            event,
            source_event_fingerprint,
            source,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn queue_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        outcome_kind: &str,
        output: Value,
        event: Option<&AiReplayableSubscriptionEvent>,
        source_event_fingerprint: Option<String>,
        mut source: AiDataSourceRef,
    ) -> Result<(), OutcomeQueueError> {
        // Every outcome reveals information about the compiled wait, even
        // when it contains only a runtime error code and no selected data.
        source.classification = source
            .classification
            .max(opened.descriptor.maximum_classification);
        enforce_size(&output, self.limits.maximum_event_bytes)?;
        // Delivery re-proves the exact resolved subscription before any
        // outcome is protected or queued.
        self.current_subscription_capability(
            &opened.descriptor.id,
            &opened.waiter.capability_fingerprint,
        )?;
        self.readmit_stored_broker_call(
            opened.resolved_call.as_ref(),
            &opened.principal_reference,
            &opened.waiter,
        )
        .await?;
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(
                &opened.principal_reference,
                &opened.descriptor,
                &opened.request,
            )
            .await?;
        self.ensure_fresh(preauthorization.principal(), &opened.principal_reference)?;
        let scope = AiScope {
            kind: opened.waiter.scope_kind.clone(),
            id: opened.waiter.scope_id.clone(),
            tenant_id: opened.waiter.tenant_id.clone(),
        };
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &opened.rule_fingerprint,
            opened.rule_usage,
            &opened.waiter.capability_fingerprint,
        )
        .await?;
        let bytes = crate::provider::tool_result_egress_bytes(
            &opened.provider_call_id,
            &opened.tool_id,
            &output,
        );
        let manifest = opened.route.subscription_wait_manifest(
            scope.clone(),
            AiSessionId(opened.waiter.session_id),
            claim.run_id,
            opened.provider_kind.clone(),
            opened.provider_model.clone(),
            source,
            bytes,
        );
        let decision = self
            .runtime
            .authorize_egress(&opened.principal_reference, &manifest)
            .await?;
        self.egress_audit.record(&manifest, &decision).await?;
        if decision.authorize(&manifest).is_err() {
            return Err(OutcomeQueueError::AuditedEgressDenied);
        }
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let position =
            event.map_or_else(|| opened.position.clone(), |event| event.position().clone());
        let cursor_fingerprint = position.fingerprint().to_owned();
        let protected_cursor = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    claim.waiter_id.0,
                    "protected_cursor",
                    &scope,
                ),
                serde_json::to_value(&position).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let event_increment = if event.is_some() { 1 } else { 0 };
        let events_examined = opened
            .waiter
            .events_examined
            .checked_add(event_increment)
            .ok_or(AiError::PersistenceFailed)?;
        let id = Uuid::new_v4();
        let outcome_plaintext = json!({
            "formatVersion": 1,
            "waiterId": claim.waiter_id,
            "outcomeKind": outcome_kind,
            "sourceEventFingerprint": source_event_fingerprint,
            "sourceEvent": event.map(AiReplayableSubscriptionEvent::checkpoint_value),
            "output": output,
            "egressManifest": manifest,
            "egressDecisionId": decision.id,
            "pendingContinuation": opened.continuation,
            "replayToolTransfers": opened.replay_transfers,
            "providerCallId": opened.provider_call_id,
            "toolId": opened.tool_id,
            "providerTurns": opened.provider_turns,
            "totalToolCalls": opened.total_tool_calls,
        });
        let outcome_fingerprint = canonical_json_hash(&outcome_plaintext)?;
        let protected_outcome = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_wait_adoptions",
                    id,
                    "protected_outcome",
                    &scope,
                ),
                outcome_plaintext,
            )
            .await?;
        let checkpoint_plaintext = json!({
            "formatVersion": 1,
            "kind": "subscription_wait_adopted",
            "waiterId": claim.waiter_id,
            "parkedCheckpointId": opened.waiter.parked_checkpoint_id,
            "parkedCheckpointFingerprint": opened.waiter.parked_checkpoint_fingerprint,
            "outcomeFingerprint": outcome_fingerprint,
            "cursorFingerprint": cursor_fingerprint,
        });
        let protected_checkpoint = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    id,
                    "protected_state",
                    &scope,
                ),
                checkpoint_plaintext,
            )
            .await?;
        let checkpoint_fingerprint = coordinator_checkpoint_hash(
            claim.run_id,
            opened.waiter.source_attempt_id,
            opened.waiter.source_lease_generation,
            id,
            "subscription_wait_adopted",
            &opened.provider_kind,
            &opened.provider_model,
            None,
            opened.budget_reservation_id,
            &protected_checkpoint,
        )?;
        // The last checks before the durable write, after every audit,
        // protection and hashing step above: a broker or catalogue change
        // committed while those awaited still wins.
        self.current_subscription_capability(
            &opened.descriptor.id,
            &opened.waiter.capability_fingerprint,
        )?;
        self.readmit_stored_broker_call(
            opened.resolved_call.as_ref(),
            &opened.principal_reference,
            &opened.waiter,
        )
        .await?;
        self.persist_adoption(
            claim,
            PreparedWaitAdoption {
                id,
                outcome_kind: outcome_kind.to_owned(),
                source_event_fingerprint,
                cursor_fingerprint,
                protected_cursor,
                events_examined,
                outcome_fingerprint,
                protected_outcome,
                checkpoint_fingerprint,
                protected_checkpoint,
            },
        )
        .await
        .map_err(OutcomeQueueError::Other)
    }

    async fn persist_adoption(
        &self,
        claim: &AiSubscriptionWaitClaim,
        adoption: PreparedWaitAdoption,
    ) -> Result<(), AiError> {
        let claim = claim.clone();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let adoption = adoption.clone();
            let claim = claim.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&waiter.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::WaitingSubscription.as_str()
                            || run.attempt_id.is_some()
                            || run.lease_owner.is_some()
                            || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
                            || call.run_id != run.id
                            || call.state != "waiting_subscription"
                            || call.completed_at.is_some()
                            || adoption.events_examined > waiter.maximum_events
                            || adoption.events_examined
                                != waiter
                                    .events_examined
                                    .checked_add(if adoption.outcome_kind == "timeout" {
                                        0
                                    } else {
                                        1
                                    })
                                    .ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let existing = tx
                            .query::<AiSubscriptionWaitAdoptionRecord>()
                            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                                waiter_id: Some(UuidFilter {
                                    eq: Some(waiter.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !existing.is_empty() {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    cursor_fingerprint: Some(adoption.cursor_fingerprint.clone()),
                                    protected_cursor: Some(Some(adoption.protected_cursor.clone())),
                                    events_examined: Some(adoption.events_examined),
                                    state: Some("adopted".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiSubscriptionWaitAdoptionRecord>(
                            CreateAiSubscriptionWaitAdoptionRecordInput {
                                id: adoption.id,
                                waiter_id: waiter.id,
                                run_id: run.id,
                                tool_call_id: waiter.tool_call_id,
                                outcome_kind: adoption.outcome_kind,
                                source_event_fingerprint: adoption.source_event_fingerprint,
                                cursor_fingerprint: adoption.cursor_fingerprint,
                                outcome_fingerprint: adoption.outcome_fingerprint,
                                checkpoint_fingerprint: adoption.checkpoint_fingerprint.clone(),
                                protected_outcome: Some(adoption.protected_outcome),
                                state: "queued".to_owned(),
                                queued_at: now.unix_timestamp(),
                                claimed_attempt_id: None,
                                claimed_lease_generation: None,
                                consumed_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: adoption.id,
                            run_id: run.id,
                            attempt_id: waiter.source_attempt_id,
                            lease_generation: waiter.source_lease_generation,
                            checkpoint_kind: "subscription_wait_adopted".to_owned(),
                            provider_response_id: None,
                            budget_reservation_id: call.budget_reservation_id,
                            assistant_message_id: None,
                            protected_state: Some(adoption.protected_checkpoint),
                            checkpoint_hash: adoption.checkpoint_fingerprint,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(AiRunState::Queued.as_str().to_owned()),
                                    next_attempt_at: Some(Some(now.unix_timestamp())),
                                    latest_checkpoint_id: Some(Some(adoption.id)),
                                    error_code: Some(Some("checkpoint_adoption_ready".to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: waiter.owner_principal_kind,
                            actor_subject: waiter.owner_subject,
                            action: "ai.subscription_wait.adopt".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: waiter.id.to_string(),
                            outcome: "queued".to_owned(),
                            reason_code: "bounded_outcome_adopted".to_owned(),
                            correlation_id: call
                                .correlation_id
                                .unwrap_or_else(|| waiter.id.to_string()),
                            causation_id: Some(adoption.id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    async fn close_claim(
        &self,
        claim: &AiSubscriptionWaitClaim,
        final_state: AiRunState,
        reason_code: &str,
    ) -> Result<(), AiError> {
        if !matches!(
            final_state,
            AiRunState::Failed | AiRunState::Cancelled | AiRunState::RecoveryRequired
        ) {
            return Err(AiError::Conflict);
        }
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            let reason_code = reason_code.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&waiter.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::WaitingSubscription.as_str()
                            || !AiRunState::WaitingSubscription.can_transition_to(final_state)
                            || call.state != "waiting_subscription"
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let waiter_state = match final_state {
                            AiRunState::Cancelled => "cancelled",
                            AiRunState::RecoveryRequired => "recovery_required",
                            _ => "failed",
                        };
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    authorization_code: Some(Some(reason_code.clone())),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some(reason_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(final_state.as_str().to_owned()),
                                    next_attempt_at: Some(None),
                                    error_code: Some(Some(reason_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        append_terminal_run_event(tx, &run, final_state, Some(&reason_code), now)
                            .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    async fn adopt_wait(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let checkpoint = AiRunCheckpointRecord::find_by_id(self.custody_database(), &checkpoint_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind != "subscription_wait_adopted" {
            return Ok(None);
        }
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if lease.latest_checkpoint_id() != Some(checkpoint_id)
            || waiter.state != "adopted"
            || waiter.run_id != lease.run_id().0
            || waiter.session_id != lease.session_id().0
            || adoption.waiter_id != waiter.id
            || adoption.run_id != waiter.run_id
            || adoption.tool_call_id != waiter.tool_call_id
            || adoption.state != "queued"
            || adoption.claimed_attempt_id.is_some()
            || adoption.claimed_lease_generation.is_some()
            || adoption.consumed_at.is_some()
            || adoption.checkpoint_fingerprint != checkpoint.checkpoint_hash
            || checkpoint.run_id != waiter.run_id
            || checkpoint.attempt_id != waiter.source_attempt_id
            || checkpoint.lease_generation != waiter.source_lease_generation
            || checkpoint.protected_state.is_none()
            || adoption.protected_outcome.is_none()
        {
            return Err(AiError::Conflict);
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if &principal_reference != lease.principal_reference()
            || canonical_json_hash(&waiter.principal_reference)?
                != waiter.principal_reference_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let principal = self
            .runtime
            .resolve_current_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_session(&principal, &session, lease, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                waiter
                    .protected_request
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let request_payload: ProtectedWaitRequest =
            serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
        let outcome_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_wait_adoptions",
                    adoption.id,
                    "protected_outcome",
                    &scope,
                ),
                adoption
                    .protected_outcome
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        if canonical_json_hash(&outcome_value)? != adoption.outcome_fingerprint {
            return Err(AiError::Conflict);
        }
        let mut outcome: ProtectedWaitOutcome =
            serde_json::from_value(outcome_value).map_err(|_| AiError::PersistenceFailed)?;
        let provider: ProtectedProviderResult =
            serde_json::from_value(request_payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        let (subscription_id, subscription_plan) =
            Self::stored_subscription_call(&request_payload, provider_tool)?;
        // Resumption re-proves the exact resolved subscription: a removed or
        // replaced capability is stale and nothing is delivered.
        self.current_subscription_capability(
            &subscription_id,
            &request_payload.capability_fingerprint,
        )?;
        self.readmit_stored_broker_call(
            request_payload.resolved_call.as_ref(),
            &principal_reference,
            &waiter,
        )
        .await?;
        let direct_definition_matches = if request_payload.resolved_call.is_none() {
            let provider_definition = self
                .runtime
                .tool_catalog()
                .subscription_capability_model_definition(
                    &subscription_id,
                    provider_tool.provider_name.clone(),
                )?;
            provider_definition.provider_name == provider_tool.provider_name
                && provider_definition.fingerprint == provider_tool.tool_fingerprint
        } else {
            true
        };
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &subscription_id,
                &request_payload.capability_fingerprint,
                subscription_plan,
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            _,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if outcome.format_version != 1
            || outcome.waiter_id.0 != waiter.id
            || outcome.outcome_kind != adoption.outcome_kind
            || outcome.source_event_fingerprint != adoption.source_event_fingerprint
            || outcome.egress_decision_id.0.is_nil()
            || outcome.provider_call_id != provider_tool.call_id
            || outcome.tool_id != provider_tool.tool_id
            || outcome.provider_turns != request_payload.provider_turns
            || outcome.total_tool_calls != request_payload.total_tool_calls
            || !valid_provider_snapshot(&provider, &outcome.pending_continuation)
            || !direct_definition_matches
            || descriptor != request_payload.descriptor
            || disclosure_schema != request_payload.disclosure_schema
            || variables != request_payload.variables
            || condition != request_payload.condition
            || i64::from(maximum_events) != waiter.maximum_events
            || capability_fingerprint != waiter.capability_fingerprint
            || plan_fingerprint != waiter.plan_fingerprint
            || descriptor.fingerprint != waiter.compiled_descriptor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        // The durable tool-call row still records both identities: the
        // provider-facing call the result answers and the resolved
        // subscription it observed.
        let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if !valid_provider_identity(&call)
            || !row_records_parts(
                &call,
                &provider_tool.call_id,
                &provider_tool.tool_id,
                &provider_tool.tool_fingerprint,
                &provider_tool.arguments,
            )?
            || request_payload.resolved_call.is_some() != call.provider_tool_id.is_some()
            || call.tool_id != subscription_id.as_str()
            || call.tool_fingerprint != waiter.capability_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Conflict)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id: AiToolCallId(waiter.tool_call_id),
                scope: scope.clone(),
                correlation_id: request_payload.correlation_id,
                causation_id: provider.budget_reservation_id.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(&principal_reference, &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), &principal_reference)?;
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &request_payload.rule_fingerprint,
            request_payload.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let resolved = self.sources.resolve_compiled(&descriptor)?;
        if resolved.descriptor.source_id() != waiter.source_id
            || resolved.descriptor.fingerprint() != waiter.source_registration_fingerprint
        {
            return Err(AiError::Conflict);
        }
        if let Some(event_value) = outcome.source_event {
            let event = AiReplayableSubscriptionEvent::from_checkpoint_value(event_value)
                .map_err(map_source)?;
            let event_response = resolved
                .source
                .authorize_event(preauthorization.principal(), &request, &event)
                .await
                .map_err(map_source)?;
            let validated = self.runtime.validate_compiled_subscription_event(
                &descriptor,
                &disclosure_schema,
                event_response,
                &preauthorization,
            )?;
            let expected_event_fingerprint = canonical_json_hash(&json!({
                "eventId": event.event_id(),
                "positionFingerprint": event.position().fingerprint(),
                "output": validated.model_output(),
            }))?;
            if (outcome.outcome_kind == "matched" && validated.model_output() != outcome.output)
                || !matches!(outcome.outcome_kind.as_str(), "matched" | "event_limit")
                || outcome.source_event_fingerprint.as_deref()
                    != Some(expected_event_fingerprint.as_str())
            {
                return Err(AiError::Conflict);
            }
        } else if outcome.source_event_fingerprint.is_some() || outcome.outcome_kind == "matched" {
            return Err(AiError::Conflict);
        }
        let route =
            AiToolResultEgressRoute::from_checkpoint_value(request_payload.result_egress_route)?;
        if outcome.egress_manifest.maximum_classification() < descriptor.maximum_classification
            || !route.matches_manifest(
                &outcome.egress_manifest,
                lease,
                &scope,
                provider.provider_kind.as_str(),
                &provider.provider_model,
            )
        {
            return Err(AiError::Conflict);
        }
        // A queued outcome written by an older version may quote only the
        // output. Reauthorize the full result at adoption before dispatch.
        outcome.egress_manifest.estimated_bytes =
            outcome
                .egress_manifest
                .estimated_bytes
                .max(crate::provider::tool_result_egress_bytes(
                    &outcome.provider_call_id,
                    &outcome.tool_id,
                    &outcome.output,
                ));
        let decision = self
            .runtime
            .authorize_egress(&principal_reference, &outcome.egress_manifest)
            .await?;
        self.egress_audit
            .record(&outcome.egress_manifest, &decision)
            .await?;
        if decision.authorize(&outcome.egress_manifest).is_err() {
            self.close_adoption_egress_denied(lease, &waiter, &adoption)
                .await?;
            return Err(AiError::EgressDenied);
        }
        let continuation = crate::AiAgentContinuation::from_subscription_result(
            outcome.pending_continuation,
            provider.reasoning_effort,
            outcome.provider_call_id,
            outcome.tool_id,
            outcome.output,
            outcome.egress_manifest,
            outcome.replay_tool_transfers,
        )?;
        self.claim_adoption(lease, &adoption).await?;
        Ok(Some(crate::AiAdoptedReadOnlyToolBatch::new(
            adoption.id,
            outcome.provider_turns,
            outcome.total_tool_calls,
            scope,
            continuation,
            request_payload.rule_fingerprint,
            request_payload.rule_usage,
        )))
    }

    async fn close_adoption_egress_denied(
        &self,
        lease: &AiRunLease,
        waiter: &AiSubscriptionWaiterRecord,
        adoption: &AiSubscriptionWaitAdoptionRecord,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        let waiter_id = waiter.id;
        let adoption_id = adoption.id;
        let tool_call_id = adoption.tool_call_id;
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        let adoption = tx
                            .find_by_id::<AiSubscriptionWaitAdoptionRecord>(&adoption_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::Running.as_str()
                            || !AiRunState::Running.can_transition_to(AiRunState::Failed)
                            || run.latest_checkpoint_id != Some(adoption.id)
                            || adoption.run_id != run.id
                            || adoption.waiter_id != waiter.id
                            || adoption.tool_call_id != waiter.tool_call_id
                            || adoption.state != "queued"
                            || adoption.claimed_attempt_id.is_some()
                            || adoption.claimed_lease_generation.is_some()
                            || adoption.consumed_at.is_some()
                            || waiter.run_id != run.id
                            || waiter.session_id != run.session_id
                            || waiter.state != "adopted"
                            || waiter.claim_owner.is_some()
                            || waiter.claim_expires_at.is_some()
                            || call.run_id != run.id
                            || call.state != "waiting_subscription"
                            || call.completed_at.is_some()
                            || step.run_id != run.id
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let reason_code = "subscription_egress_denied";
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput {
                                    state: Some(StringFilter {
                                        eq: Some("queued".to_owned()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("failed".to_owned()),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("failed".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some("failed".to_owned()),
                                    authorization_code: Some(Some(reason_code.to_owned())),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some("failed".to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some(reason_code.to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (run.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::Failed.as_str().to_owned()),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    next_attempt_at: Some(None),
                                    latest_checkpoint_id: Some(None),
                                    error_code: Some(Some(reason_code.to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        append_attempt_outcome(
                            tx,
                            &lease,
                            AiRunState::Failed,
                            reason_code.to_owned(),
                            None,
                            now,
                        )
                        .await?;
                        append_terminal_run_event(
                            tx,
                            &run,
                            AiRunState::Failed,
                            Some(reason_code),
                            now,
                        )
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    async fn adoption_egress_denied_closed(&self, lease: &AiRunLease) -> Result<bool, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(false);
        };
        let Some(adoption) =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        if adoption.run_id != lease.run_id().0 || adoption.state != "failed" {
            return Ok(false);
        }
        let Some(run) = AiRunRecord::find_by_id(self.custody_database(), &lease.run_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        let Some(waiter) =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        let Some(call) =
            AiToolCallRecord::find_by_id(self.custody_database(), &adoption.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        let Some(step) =
            AiRunStepRecord::find_by_id(self.custody_database(), &adoption.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        Ok(run.state == AiRunState::Failed.as_str()
            && run.error_code.as_deref() == Some("subscription_egress_denied")
            && run.attempt_id == Some(lease.attempt_id())
            && run.lease_generation == lease.lease_generation()
            && run.latest_checkpoint_id.is_none()
            && waiter.run_id == run.id
            && waiter.state == "failed"
            && call.run_id == run.id
            && call.state == "failed"
            && call.authorization_code.as_deref() == Some("subscription_egress_denied")
            && step.run_id == run.id
            && step.state == "failed"
            && step.error_code.as_deref() == Some("subscription_egress_denied"))
    }

    async fn claim_adoption(
        &self,
        lease: &AiRunLease,
        adoption: &AiSubscriptionWaitAdoptionRecord,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        let adoption = adoption.clone();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        load_and_validate_active_lease(tx, &lease, now).await?;
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput {
                                    state: Some(StringFilter {
                                        eq: Some("queued".to_owned()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("claimed".to_owned()),
                                    claimed_attempt_id: Some(Some(lease.attempt_id())),
                                    claimed_lease_generation: Some(Some(lease.lease_generation())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    /// Re-proves, immediately before consumption hands the adopted result to
    /// the provider, that the wait's subscription is still the registered
    /// capability and, for a broker-routed wait, that the broker still admits
    /// it for the registering run.
    ///
    /// Broker admission is the last step, after the protected request has
    /// been reopened, so a revocation committed while adoption or reopening
    /// awaited still refuses the delivery. The check cannot be atomic with
    /// the provider transport that follows; what is guaranteed is ordering.
    async fn readmit_before_consume(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<(), AiError> {
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if waiter.run_id != lease.run_id().0
            || waiter.session_id != lease.session_id().0
            || adoption.run_id != waiter.run_id
            || call.id != waiter.tool_call_id
        {
            return Err(AiError::Conflict);
        }
        let principal_reference = lease.principal_reference();
        let principal = self
            .runtime
            .resolve_current_principal(principal_reference)
            .await?;
        self.ensure_fresh(&principal, principal_reference)?;
        let scope = record_scope(&session);
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                waiter
                    .protected_request
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let payload: ProtectedWaitRequest =
            serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
        let provider: ProtectedProviderResult =
            serde_json::from_value(payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        let (subscription_id, _) = Self::stored_subscription_call(&payload, provider_tool)?;
        if payload.resolved_call.is_some() != call.provider_tool_id.is_some()
            || call.tool_id != subscription_id.as_str()
        {
            return Err(AiError::Conflict);
        }
        self.current_subscription_capability(&subscription_id, &payload.capability_fingerprint)?;
        self.readmit_stored_broker_call(
            payload.resolved_call.as_ref(),
            principal_reference,
            &waiter,
        )
        .await
        .map(|_| ())
    }

    /// Final admission of every broker-routed wait result this run has
    /// adopted, for a coordinator to apply immediately before it hands a
    /// provider turn to the provider executor.
    ///
    /// Each adopted broker-routed wait of the run is re-checked: its
    /// subscription must still be the registered capability, and the
    /// service's broker must still hold and admit the exact entry for the
    /// registering run. The returned results are refused: a coordinator
    /// fails a turn that would deliver one now, and withholds one in
    /// stateless replay history. Direct waits are not broker-routed and are
    /// never returned.
    ///
    /// Admission reads the broker's revocation version, checks the waits,
    /// rechecks the admitted index fingerprints, and compares the version
    /// again. It retries the entire pass at most three times on drift or
    /// unstable versions. Nothing is awaited after the successful comparison.
    ///
    /// # Errors
    ///
    /// Fails closed for more than 64 adopted waits in one run, an
    /// unresolvable principal, unavailable protection, a malformed wait, or
    /// broker state that cannot be proved stable.
    pub async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError> {
        self.admit_bracketed(lease, || async { Ok(Vec::new()) })
            .await
    }

    /// Final admission bracketed by the broker's revocation version.
    ///
    /// Reads the version, checks every adopted broker-routed wait, runs
    /// `fallback` (another adapter's own admission), then rechecks each
    /// admitted wait's index fingerprint and compares the version last.
    /// On change or an unstable version, the entire pass retries up to
    /// three attempts and then fails closed. Nothing is awaited after the final comparison,
    /// so a revocation committed before it always wins.
    pub(crate) async fn admit_bracketed<F, Fut>(
        &self,
        lease: &AiRunLease,
        fallback: F,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<Vec<AiWithheldSubscriptionResult>, AiError>>,
    {
        const MAXIMUM_ATTEMPTS: usize = 3;
        for _ in 0..MAXIMUM_ATTEMPTS {
            let before = self
                .capability_broker
                .as_ref()
                .and_then(|broker| broker.revocation_version());
            let pass = Box::pin(self.check_subscription_results(lease)).await?;
            let mut withheld = pass.withheld;
            withheld.extend(fallback().await?);
            // The final comparison: nothing is awaited after it.
            if !pass.brokered || self.admission_unchanged(before, &pass.admitted) {
                return Ok(withheld);
            }
        }
        Err(AiError::Conflict)
    }

    /// Whether the broker's revocation version still reads `before` and
    /// every admitted wait's current index set is the one it was admitted
    /// against. Synchronous: no await can separate it from the caller.
    fn admission_unchanged(
        &self,
        before: Option<u64>,
        admitted: &[(crate::AiCapabilityRunBinding, String)],
    ) -> bool {
        let Some(broker) = &self.capability_broker else {
            return false;
        };
        before.is_some()
            && admitted.iter().all(|(run, fingerprint)| {
                broker
                    .current_index_set_fingerprint(run)
                    .is_ok_and(|current| &current == fingerprint)
            })
            && broker.revocation_version() == before
    }

    /// One unbracketed admission pass over the run's adopted broker-routed
    /// waits.
    async fn check_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<AdmissionPass, AiError> {
        const MAXIMUM_ADOPTED_WAITS: usize = 64;
        let waiters = AiSubscriptionWaiterRecord::query(self.custody_database().pool())
            .filter(AiSubscriptionWaiterRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(lease.run_id().0),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some("adopted".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(65)
            .fetch_all()
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?;
        if waiters.len() > MAXIMUM_ADOPTED_WAITS {
            return Err(AiError::Conflict);
        }
        let mut brokered = Vec::new();
        for waiter in waiters {
            let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if waiter.session_id != lease.session_id().0 || call.run_id != waiter.run_id {
                return Err(AiError::Conflict);
            }
            if call.provider_tool_id.is_some() {
                brokered.push((waiter, call));
            }
        }
        if brokered.is_empty() {
            return Ok(AdmissionPass::default());
        }
        // Brokered waits are admitted only through a broker that versions
        // its revocations.
        if self
            .capability_broker
            .as_ref()
            .is_none_or(|broker| !broker.has_revocation_version())
        {
            return Err(AiError::Forbidden);
        }
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let principal_reference = lease.principal_reference();
        let principal = self
            .runtime
            .resolve_current_principal(principal_reference)
            .await?;
        self.ensure_fresh(&principal, principal_reference)?;
        let scope = record_scope(&session);
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let mut pass = AdmissionPass {
            brokered: true,
            ..AdmissionPass::default()
        };
        for (waiter, call) in brokered {
            let request_value = self
                .open(
                    &policy,
                    content_context(
                        "graphql_orm_ai_subscription_waiters",
                        waiter.id,
                        "protected_request",
                        &scope,
                    ),
                    waiter
                        .protected_request
                        .as_ref()
                        .ok_or(AiError::PersistenceFailed)?,
                )
                .await?;
            let payload: ProtectedWaitRequest =
                serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
            let resolved = payload.resolved_call.as_ref().ok_or(AiError::Conflict)?;
            if resolved.tool_id != call.tool_id
                || resolved.tool_fingerprint != call.tool_fingerprint
            {
                return Err(AiError::Conflict);
            }
            let admitted = match self.current_subscription_capability(
                &AiToolId::parse(resolved.tool_id.clone())?,
                &resolved.tool_fingerprint,
            ) {
                Ok(()) => {
                    Box::pin(self.readmit_stored_broker_call(
                        Some(resolved),
                        principal_reference,
                        &waiter,
                    ))
                    .await
                }
                Err(error) => Err(error),
            };
            match admitted {
                Ok(Some(observed)) => pass.admitted.push(observed),
                Ok(None) => return Err(AiError::Conflict),
                Err(error) if capability_is_stale(&error) => {
                    pass.withheld.push(AiWithheldSubscriptionResult::new(
                        call.provider_call_id,
                        AiSubscriptionResultRefusal::CapabilityStale,
                    ));
                }
                Err(AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed) => {
                    pass.withheld.push(AiWithheldSubscriptionResult::new(
                        call.provider_call_id,
                        AiSubscriptionResultRefusal::AuthorityRevoked,
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(pass)
    }

    async fn consume_wait_adoption(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        Box::pin(self.readmit_before_consume(lease, checkpoint_id)).await?;
        let lease = lease.clone();
        let now = canonical_second(self.clock.now());
        let ttl = self.run_service.lease_ttl();
        let updated = retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        let adoption = tx
                            .find_by_id::<AiSubscriptionWaitAdoptionRecord>(&checkpoint_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&adoption.waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&adoption.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&adoption.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.latest_checkpoint_id != Some(checkpoint_id)
                            || adoption.state != "claimed"
                            || adoption.claimed_attempt_id != Some(lease.attempt_id())
                            || adoption.claimed_lease_generation != Some(lease.lease_generation())
                            || adoption.consumed_at.is_some()
                            || waiter.state != "adopted"
                            || call.state != "waiting_subscription"
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput::default(),
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("consumed".to_owned()),
                                    consumed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some("completed".to_owned()),
                                    authorization_code: Some(Some(
                                        "subscription_wait_adopted".to_owned()
                                    )),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some("completed".to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expires = now
                            .checked_add(ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        match tx
                            .compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    latest_checkpoint_id: Some(None),
                                    lease_expires_at: Some(Some(expires.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(run) => Ok(run),
                            _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        crate::orm_runs::lease_from_record(&updated).map_err(map_orm)
    }

    async fn open_claim(&self, claim: &AiSubscriptionWaitClaim) -> Result<OpenedWait, AiError> {
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &claim.waiter_id.0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let now = self.clock.now().unix_timestamp();
        if waiter.run_id != claim.run_id.0
            || waiter.state != "claimed"
            || waiter.claim_owner.as_deref() != Some(claim.worker_id.as_str())
            || waiter.claim_generation != claim.claim_generation
            || waiter.claim_expires_at != Some(claim.claim_expires_at.unix_timestamp())
            || waiter.claim_expires_at.is_none_or(|expires| expires <= now)
            || waiter.row_version != claim.row_version
        {
            return Err(AiError::Conflict);
        }
        let session = AiSessionRecord::find_by_id(self.custody_database(), &waiter.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let run = AiRunRecord::find_by_id(self.custody_database(), &waiter.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let source_checkpoint = AiRunCheckpointRecord::find_by_id(
            self.custody_database(),
            &waiter.source_checkpoint_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let parked_checkpoint = AiRunCheckpointRecord::find_by_id(
            self.custody_database(),
            &waiter.parked_checkpoint_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if run.session_id != waiter.session_id
            || run.state != AiRunState::WaitingSubscription.as_str()
            || run.attempt_id.is_some()
            || run.lease_owner.is_some()
            || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
            || call.run_id != run.id
            || call.state != "waiting_subscription"
            || call.id != waiter.tool_call_id
            || call.completed_at.is_some()
            || source_checkpoint.id != waiter.source_checkpoint_id
            || source_checkpoint.run_id != waiter.run_id
            || source_checkpoint.attempt_id != waiter.source_attempt_id
            || source_checkpoint.lease_generation != waiter.source_lease_generation
            || source_checkpoint.checkpoint_kind != "provider_turn_persisted"
            || source_checkpoint.checkpoint_hash != waiter.source_checkpoint_fingerprint
            || parked_checkpoint.id != waiter.parked_checkpoint_id
            || parked_checkpoint.run_id != waiter.run_id
            || parked_checkpoint.attempt_id != waiter.source_attempt_id
            || parked_checkpoint.lease_generation != waiter.source_lease_generation
            || parked_checkpoint.checkpoint_kind != "subscription_wait_parked"
            || parked_checkpoint.checkpoint_hash != waiter.parked_checkpoint_fingerprint
            || parked_checkpoint.protected_state.is_none()
        {
            return Err(AiError::Conflict);
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if canonical_json_hash(&waiter.principal_reference)?
            != waiter.principal_reference_fingerprint
            || principal_reference.subject != waiter.owner_subject
        {
            return Err(AiError::Conflict);
        }
        let principal = self
            .runtime
            .resolve_current_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_waiter_session(&principal, &session, &waiter, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let protected_request = waiter
            .protected_request
            .as_ref()
            .ok_or(AiError::PersistenceFailed)?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                protected_request,
            )
            .await?;
        enforce_size(&request_value, self.limits.maximum_protected_request_bytes)?;
        let payload: ProtectedWaitRequest = serde_json::from_value(request_value.clone())
            .map_err(|_| AiError::PersistenceFailed)?;
        let cursor_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_cursor",
                    &scope,
                ),
                waiter
                    .protected_cursor
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let position: AiSubscriptionReplayPosition =
            serde_json::from_value(cursor_value).map_err(|_| AiError::PersistenceFailed)?;
        if !position.has_valid_fingerprint() || position.fingerprint() != waiter.cursor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let provider: ProtectedProviderResult =
            serde_json::from_value(payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        // The provider-facing call this wait answers, and the subscription
        // it observes: the same for a direct wait, the stored resolution for
        // a broker-routed one.
        let (subscription_id, subscription_plan) =
            Self::stored_subscription_call(&payload, provider_tool)?;
        if payload.scope != scope
            || payload.source_id != waiter.source_id
            || payload.source_registration_fingerprint != waiter.source_registration_fingerprint
            || payload.capability_fingerprint != waiter.capability_fingerprint
            || payload.plan_fingerprint != waiter.plan_fingerprint
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || !(1..=2).contains(&provider.format_version)
            || provider.session_id != waiter.session_id
            || provider.run_id != waiter.run_id
            || provider.attempt_id != waiter.source_attempt_id
            || provider.lease_generation != waiter.source_lease_generation
            || provider.tool_calls.len() != 1
            || !valid_provider_snapshot(&provider, &payload.pending_continuation)
            || provider.budget_reservation_id
                != call.budget_reservation_id.ok_or(AiError::Conflict)?
            || provider.provider_response_id != call.provider_response_id
            || provider.provider_kind.as_str()
                != call.provider_kind.as_deref().ok_or(AiError::Conflict)?
            || provider.provider_model != call.provider_model.as_deref().ok_or(AiError::Conflict)?
            || !row_records_parts(
                &call,
                &provider_tool.call_id,
                &provider_tool.tool_id,
                &provider_tool.tool_fingerprint,
                &provider_tool.arguments,
            )?
            || (payload.resolved_call.is_some() != call.provider_tool_id.is_some())
            || call.tool_id != subscription_id.as_str()
            || call.tool_fingerprint != payload.capability_fingerprint
            || canonical_json_hash(&subscription_plan)? != call.argument_hash
            || canonical_json_hash(&payload.variables)? != waiter.variables_fingerprint
            || canonical_json_hash(
                &serde_json::to_value(&payload.condition)
                    .map_err(|_| AiError::PersistenceFailed)?,
            )? != waiter.condition_fingerprint
        {
            return Err(AiError::Conflict);
        }
        // A removed or replaced subscription is stale before anything else
        // is compared against it; a broker-routed one must also still be
        // admitted by the broker it was registered through.
        self.current_subscription_capability(&subscription_id, &payload.capability_fingerprint)?;
        self.readmit_stored_broker_call(
            payload.resolved_call.as_ref(),
            &principal_reference,
            &waiter,
        )
        .await?;
        if payload.resolved_call.is_none() {
            let provider_definition = self
                .runtime
                .tool_catalog()
                .subscription_capability_model_definition(
                    &subscription_id,
                    provider_tool.provider_name.clone(),
                )?;
            if provider_definition.provider_name != provider_tool.provider_name
                || provider_definition.fingerprint != provider_tool.tool_fingerprint
            {
                return Err(AiError::Conflict);
            }
        }
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &subscription_id,
                &payload.capability_fingerprint,
                subscription_plan,
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            _timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if descriptor != payload.descriptor
            || disclosure_schema != payload.disclosure_schema
            || variables != payload.variables
            || condition != payload.condition
            || i64::from(maximum_events) != waiter.maximum_events
            || capability_fingerprint != waiter.capability_fingerprint
            || plan_fingerprint != waiter.plan_fingerprint
            || descriptor.fingerprint != waiter.compiled_descriptor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Conflict)?;
        let semantic = contract.semantic_operation().ok_or(AiError::Conflict)?;
        if contract.target_id.as_str() != waiter.target_id
            || contract.schema_fingerprint != waiter.target_schema_fingerprint
            || contract.operation_name != waiter.operation_name
            || contract.document_hash != waiter.operation_document_hash
            || contract.result_projection_fingerprint != waiter.result_projection_fingerprint
            || contract.disclosure_schema_fingerprint != waiter.disclosure_schema_fingerprint
            || semantic.catalog_fingerprint() != waiter.semantic_catalog_fingerprint
            || semantic.operation_fingerprint() != waiter.operation_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation: GraphqlInvocationContext {
                run_id: crate::AiRunId(waiter.run_id),
                tool_call_id: AiToolCallId(waiter.tool_call_id),
                scope: scope.clone(),
                correlation_id: payload.correlation_id.clone(),
                causation_id: provider.budget_reservation_id.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(&principal_reference, &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), &principal_reference)?;
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &payload.rule_fingerprint,
            payload.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let source = self.sources.resolve_compiled(&descriptor)?;
        if source.descriptor.source_id() != waiter.source_id
            || source.descriptor.fingerprint() != waiter.source_registration_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        Ok(OpenedWait {
            waiter,
            principal_reference,
            descriptor,
            disclosure_schema,
            condition,
            request,
            route,
            continuation: payload.pending_continuation,
            replay_transfers: payload.replay_tool_transfers,
            provider_kind: provider.provider_kind.as_str().to_owned(),
            provider_model: provider.provider_model,
            budget_reservation_id: provider.budget_reservation_id,
            provider_call_id: provider_tool.call_id.clone(),
            tool_id: provider_tool.tool_id.clone(),
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            position,
            resolved_call: payload.resolved_call,
        })
    }

    /// Resolves the one provider call of a registration to the subscription
    /// it registers.
    ///
    /// A direct call is its own subscription. A broker call must be the
    /// exact offered `graphql.capabilities.execute` definition of the
    /// attached delivery, on a session that brokers subscriptions, and must
    /// resolve (loaded binding, current index, host capability policy) to a
    /// generated subscription that is still the registered one. A broker
    /// call of any other kind, or without the delivery or the opt-in, is
    /// refused. Resolution is not authorization: the caller classifies and
    /// authorizes the resolved subscription.
    async fn resolve_registration_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiSubscriptionWaitRegistrationContext,
    ) -> Result<
        (
            ResolvedApplicationCall,
            Option<crate::AiCapabilityRunBinding>,
        ),
        AiError,
    > {
        let call = provider_result
            .tool_calls()
            .first()
            .ok_or(AiError::Conflict)?;
        let Some(operation) = crate::AiCapabilityBrokerOperation::from_tool_id(call.tool_id())
        else {
            return Ok((ResolvedApplicationCall::direct(call), None));
        };
        let delivery = context.delivery.as_ref().ok_or(AiError::Forbidden)?;
        let broker = self.capability_broker.as_ref().ok_or(AiError::Forbidden)?;
        // Final admission compares the broker's revocation version; a broker
        // without one could never prove a delivery current.
        if !broker.has_revocation_version() {
            return Err(AiError::Forbidden);
        }
        let session = delivery.session();
        if operation != crate::AiCapabilityBrokerOperation::Execute
            || !session.brokers_subscriptions()
        {
            return Err(AiError::Forbidden);
        }
        offered_broker_operation(provider_result, call, delivery)?;
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_result.provider_kind().clone(),
            delivery.session_binding(),
        );
        let delivery_broker = self.runtime.bind_capability_broker(delivery.broker());
        let execution = Box::pin(delivery_broker.authorize_broker_execution(
            lease.principal_reference(),
            &run,
            session,
            call.arguments(),
        ))
        .await?;
        if !execution.is_subscription_wait() {
            return Err(AiError::Forbidden);
        }
        self.current_subscription_capability(
            execution.capability_id(),
            execution.capability_fingerprint(),
        )?;
        // The service's own broker, which later claims re-admit through,
        // must admit the resolution now.
        Box::pin(broker.readmit_brokered_subscription(
            lease.principal_reference(),
            &run,
            execution.capability_id(),
            execution.capability_fingerprint(),
        ))
        .await?;
        let resolved = ResolvedApplicationCall {
            provider_call_id: call.call_id().to_owned(),
            provider_tool_id: call.tool_id().clone(),
            provider_tool_fingerprint: call.tool_fingerprint().to_owned(),
            provider_argument_hash: canonical_json_hash(call.arguments())?,
            tool_id: execution.capability_id().clone(),
            tool_fingerprint: execution.capability_fingerprint().to_owned(),
            arguments: execution.into_plan(),
            rule_fingerprint: Some(context.rules.rules().fingerprint().to_owned()),
        }
        .bind_provider_call(call)?;
        Ok((resolved, Some(run)))
    }

    /// Re-runs broker admission for one broker-routed wait: the service's
    /// broker must still hold and admit the exact resolved subscription for
    /// the registering run. A direct wait has nothing to re-admit.
    async fn readmit_stored_broker_call(
        &self,
        resolved: Option<&ProtectedResolvedCall>,
        principal_reference: &PrincipalReference,
        waiter: &AiSubscriptionWaiterRecord,
    ) -> Result<Option<(crate::AiCapabilityRunBinding, String)>, AiError> {
        let Some(resolved) = resolved else {
            return Ok(None);
        };
        let broker = self.capability_broker.as_ref().ok_or(AiError::Forbidden)?;
        let run = resolved.broker_run.binding(waiter)?;
        let index_fingerprint = Box::pin(broker.readmit_brokered_subscription(
            principal_reference,
            &run,
            &AiToolId::parse(resolved.tool_id.clone())?,
            &resolved.tool_fingerprint,
        ))
        .await?;
        Ok(Some((run, index_fingerprint)))
    }

    /// Proves the registered subscription capability `id` still carries the
    /// exact fingerprint a wait was registered against.
    ///
    /// A capability that was removed or replaced is
    /// [`crate::AI_CAPABILITY_STALE`]: the wait closes as `capability_stale`
    /// rather than observing or delivering under a different contract.
    fn current_subscription_capability(
        &self,
        id: &AiToolId,
        expected_fingerprint: &str,
    ) -> Result<(), AiError> {
        match self.runtime.tool_catalog().subscription_capability(id) {
            Some(capability) if capability.fingerprint() == expected_fingerprint => Ok(()),
            _ => Err(AiError::InvalidInput(crate::AI_CAPABILITY_STALE.to_owned())),
        }
    }

    /// The subscription one stored wait observes: its resolved identity and
    /// closed plan.
    ///
    /// A direct wait (`formatVersion` 1) observes its provider call. A
    /// broker-routed wait (`formatVersion` 2) observes the resolved call it
    /// stored, and its provider call must be the exact fixed-broker execute
    /// definition with the arguments the resolution recorded. Anything else
    /// is a conflict.
    fn stored_subscription_call(
        payload: &ProtectedWaitRequest,
        provider_tool: &ProtectedProviderToolCall,
    ) -> Result<(AiToolId, Value), AiError> {
        match (payload.format_version, payload.resolved_call.as_ref()) {
            (1, None) => {
                if crate::AiCapabilityBrokerOperation::from_tool_id(&AiToolId::parse(
                    provider_tool.tool_id.clone(),
                )?)
                .is_some()
                {
                    return Err(AiError::Conflict);
                }
                Ok((
                    AiToolId::parse(provider_tool.tool_id.clone())?,
                    provider_tool.arguments.clone(),
                ))
            }
            (2, Some(resolved)) => {
                if provider_tool.tool_id != crate::AI_CAPABILITY_EXECUTE_TOOL_ID
                    || provider_tool.tool_fingerprint
                        != crate::capability_delivery::fixed_broker_execute_fingerprint()
                    || resolved.tool_id == provider_tool.tool_id
                    || resolved.tool_fingerprint != payload.capability_fingerprint
                    || resolved.rule_fingerprint != payload.rule_fingerprint
                    || resolved.provider_argument_hash
                        != canonical_json_hash(&provider_tool.arguments)?
                {
                    return Err(AiError::Conflict);
                }
                Ok((
                    AiToolId::parse(resolved.tool_id.clone())?,
                    resolved.plan.clone(),
                ))
            }
            _ => Err(AiError::Conflict),
        }
    }

    fn ensure_fresh(
        &self,
        resolved: &ResolvedPrincipal,
        expected: &PrincipalReference,
    ) -> Result<(), AiError> {
        let now = self.clock.now();
        if resolved.reference() != expected
            || resolved.resolved_at() > now
            || now - resolved.resolved_at() >= self.limits.maximum_principal_age
            || expected
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }

    async fn authorize_session(
        &self,
        principal: &ResolvedPrincipal,
        session: &AiSessionRecord,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(), AiError> {
        let (kind, subject) = principal_identity(principal.principal());
        if session.id != lease.session_id().0
            || session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.state != "active"
            || session.deleted_at.is_some()
            || record_scope(session) != *scope
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    AiSessionId(session.id),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    async fn authorize_waiter_session(
        &self,
        principal: &ResolvedPrincipal,
        session: &AiSessionRecord,
        waiter: &AiSubscriptionWaiterRecord,
        scope: &AiScope,
    ) -> Result<(), AiError> {
        let (kind, subject) = principal_identity(principal.principal());
        if session.id != waiter.session_id
            || waiter.run_id.is_nil()
            || waiter.owner_principal_kind != kind
            || waiter.owner_subject != subject
            || session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.state != "active"
            || session.deleted_at.is_some()
            || record_scope(session) != *scope
            || waiter.scope_key != ai_scope_key(scope)
            || waiter.scope_kind != scope.kind
            || waiter.scope_id != scope.id
            || waiter.tenant_id != scope.tenant_id
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    AiSessionId(session.id),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    async fn current_protection_policy(
        &self,
        principal: &ResolvedPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), scope)
            .await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    /// Resolves current rules and proves they are the wait's rules and admit
    /// its subscription as an approval-free read.
    ///
    /// The subscription is classified by its **capability** fingerprint:
    /// the fingerprint of the definition a direct call was offered, and of
    /// the resolved subscription a broker call named, never the broker
    /// definition's. A rule allowlist therefore admits a subscription by
    /// the same fingerprint for both routes.
    async fn authorize_rules(
        &self,
        principal: &ResolvedPrincipal,
        scope: &AiScope,
        expected_fingerprint: &str,
        usage: AiRuleRunUsage,
        capability_fingerprint: &str,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let rules = self
            .rule_service
            .resolve_for_run(principal.principal(), scope.clone())
            .await?;
        if rules.target_scope() != scope
            || rules.fingerprint() != expected_fingerprint
            || rules.constrain_tool(
                capability_fingerprint,
                ToolMaturity::ReadOnly,
                crate::AiApprovalRule::None,
            ) != Some(crate::AiApprovalRule::None)
        {
            return Err(AiError::Forbidden);
        }
        let resolution = AiAgentRuleResolution::new(rules, self.clock.now())?;
        usage.validate(&resolution)?;
        Ok(resolution)
    }

    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .runtime
            .content_protector()
            .protect(policy, &context, value)
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &Value,
    ) -> Result<Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.runtime
            .content_protector()
            .open(policy, &context, &envelope)
            .await
            .map_err(map_protection)
    }

    async fn persist_registration(
        &self,
        lease: &AiRunLease,
        registration: PreparedWaitRegistration,
        now: OffsetDateTime,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let registration = registration.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        if run.state != AiRunState::Running.as_str() {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind
                                != registration.expected_owner_principal_kind
                            || session.owner_subject != registration.expected_owner_subject
                            || record_scope(&session) != registration.scope
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let checkpoint_id = run
                            .latest_checkpoint_id
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let checkpoint = tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(checkpoint_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if checkpoint.id != registration.source_checkpoint_id
                            || checkpoint.checkpoint_hash
                                != registration.source_checkpoint_fingerprint
                            || checkpoint.run_id != run.id
                            || checkpoint.attempt_id != lease.attempt_id()
                            || checkpoint.lease_generation != lease.lease_generation()
                            || checkpoint.checkpoint_kind != "provider_turn_persisted"
                            || checkpoint.provider_response_id != registration.provider_response_id
                            || checkpoint.budget_reservation_id
                                != Some(registration.budget_reservation_id)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expected_parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
                            lease.run_id(),
                            lease.attempt_id(),
                            lease.lease_generation(),
                            registration.parked_checkpoint_id,
                            "subscription_wait_parked",
                            &registration.provider_kind,
                            &registration.provider_model,
                            registration.provider_response_id.as_deref(),
                            registration.budget_reservation_id,
                            &registration.protected_parked_checkpoint,
                        )
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if expected_parked_checkpoint_fingerprint
                            != registration.parked_checkpoint_fingerprint
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    state: Some(
                                        AiRunState::WaitingSubscription.as_str().to_owned()
                                    ),
                                    attempt_id: Some(None),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    next_attempt_at: Some(None),
                                    latest_checkpoint_id: Some(Some(
                                        registration.parked_checkpoint_id,
                                    )),
                                    error_code: Some(Some(
                                        "subscription_wait_registered".to_owned()
                                    )),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: registration.parked_checkpoint_id,
                            run_id: run.id,
                            attempt_id: lease.attempt_id(),
                            lease_generation: lease.lease_generation(),
                            checkpoint_kind: "subscription_wait_parked".to_owned(),
                            provider_response_id: registration.provider_response_id.clone(),
                            budget_reservation_id: Some(registration.budget_reservation_id),
                            assistant_message_id: None,
                            protected_state: Some(registration.protected_parked_checkpoint),
                            checkpoint_hash: registration.parked_checkpoint_fingerprint.clone(),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunStepRecord>(CreateAiRunStepRecordInput {
                            id: registration.tool_call_id,
                            run_id: run.id,
                            step_index: registration.tool_step_index,
                            step_kind: "subscription_wait".to_owned(),
                            state: "waiting_subscription".to_owned(),
                            lease_generation: lease.lease_generation(),
                            started_at: Some(now.unix_timestamp()),
                            finished_at: None,
                            error_code: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiToolCallRecord>(CreateAiToolCallRecordInput {
                            id: registration.tool_call_id,
                            run_id: run.id,
                            provider_call_key: registration.provider_call_key,
                            provider_call_id: registration.provider_call_id,
                            provider_kind: Some(registration.provider_kind),
                            provider_model: Some(registration.provider_model),
                            provider_response_id: registration.provider_response_id,
                            budget_reservation_id: Some(registration.budget_reservation_id),
                            provider_turn_index: registration.provider_turn_index,
                            tool_call_index: 0,
                            tool_id: registration.tool_id,
                            tool_fingerprint: registration.tool_fingerprint,
                            provider_tool_id: registration.provider_tool_id,
                            provider_tool_fingerprint: registration.provider_tool_fingerprint,
                            execution_provenance: None,
                            protected_arguments: Some(registration.protected_arguments),
                            argument_hash: registration.argument_hash,
                            protected_result: None,
                            protected_result_source: None,
                            payload_purged_at: None,
                            risk: "read_only".to_owned(),
                            authorization_code: Some("waiting_subscription".to_owned()),
                            authorization_policy_version: Some(
                                registration.authorization_policy_version,
                            ),
                            authorization_state_digest: Some(
                                registration.authorization_state_digest,
                            ),
                            disclosure_schema_fingerprint: Some(
                                registration.disclosure_schema_fingerprint.clone(),
                            ),
                            result_classification: None,
                            result_egress_decision_id: None,
                            result_egress_manifest_hash: None,
                            application_audit_ref: None,
                            approval_id: None,
                            idempotency_key: None,
                            correlation_id: Some(registration.correlation_id.clone()),
                            causation_id: Some(registration.causation_id),
                            delegation_reference: None,
                            lease_generation: lease.lease_generation(),
                            state: "waiting_subscription".to_owned(),
                            completed_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiSubscriptionWaiterRecord>(
                            CreateAiSubscriptionWaiterRecordInput {
                                id: registration.waiter_id,
                                run_id: run.id,
                                session_id: session.id,
                                tool_call_id: registration.tool_call_id,
                                source_attempt_id: lease.attempt_id(),
                                source_lease_generation: lease.lease_generation(),
                                source_checkpoint_id: registration.source_checkpoint_id,
                                source_checkpoint_fingerprint: registration
                                    .source_checkpoint_fingerprint,
                                parked_checkpoint_id: registration.parked_checkpoint_id,
                                parked_checkpoint_fingerprint: registration
                                    .parked_checkpoint_fingerprint,
                                owner_principal_kind: registration
                                    .expected_owner_principal_kind
                                    .clone(),
                                owner_subject: registration.expected_owner_subject.clone(),
                                principal_reference: registration.principal_reference,
                                principal_reference_fingerprint: registration
                                    .principal_reference_fingerprint,
                                scope_key: ai_scope_key(&registration.scope),
                                scope_kind: registration.scope.kind,
                                scope_id: registration.scope.id,
                                tenant_id: registration.scope.tenant_id,
                                target_id: registration.target_id,
                                source_id: registration.source_id,
                                source_registration_fingerprint: registration
                                    .source_registration_fingerprint,
                                semantic_catalog_fingerprint: registration
                                    .semantic_catalog_fingerprint,
                                operation_fingerprint: registration.operation_fingerprint,
                                target_schema_fingerprint: registration.target_schema_fingerprint,
                                capability_fingerprint: registration.capability_fingerprint,
                                plan_fingerprint: registration.plan_fingerprint,
                                compiled_descriptor_fingerprint: registration
                                    .compiled_descriptor_fingerprint,
                                operation_name: registration.operation_name,
                                operation_document_hash: registration.operation_document_hash,
                                result_projection_fingerprint: registration
                                    .result_projection_fingerprint,
                                disclosure_schema_fingerprint: registration
                                    .disclosure_schema_fingerprint,
                                variables_fingerprint: registration.variables_fingerprint,
                                condition_fingerprint: registration.condition_fingerprint,
                                waiter_fingerprint: registration.waiter_fingerprint,
                                protected_request: Some(registration.protected_request),
                                cursor_fingerprint: registration.cursor_fingerprint,
                                protected_cursor: Some(registration.protected_cursor),
                                events_examined: 0,
                                maximum_events: registration.maximum_events,
                                expires_at: registration.expires_at,
                                state: "waiting".to_owned(),
                                claim_owner: None,
                                claim_generation: 0,
                                claim_expires_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunAttemptOutcomeRecord>(
                            CreateAiRunAttemptOutcomeRecordInput {
                                attempt_id: lease.attempt_id(),
                                run_id: run.id,
                                lease_generation: lease.lease_generation(),
                                worker_id: lease.worker_id().to_owned(),
                                final_state: AiRunState::WaitingSubscription.as_str().to_owned(),
                                outcome_code: "subscription_wait_registered".to_owned(),
                                provider_response_id: checkpoint.provider_response_id,
                                finished_at: now.unix_timestamp(),
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: registration.expected_owner_principal_kind,
                            actor_subject: registration.expected_owner_subject,
                            action: "ai.subscription_wait.register".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: registration.waiter_id.to_string(),
                            outcome: "waiting".to_owned(),
                            reason_code: "replay_then_live_registered".to_owned(),
                            correlation_id: registration.correlation_id,
                            causation_id: Some(registration.tool_call_id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

#[derive(Clone)]
struct PreparedWaitRegistration {
    waiter_id: Uuid,
    tool_call_id: Uuid,
    source_id: String,
    source_registration_fingerprint: String,
    principal_reference: serde_json::Value,
    principal_reference_fingerprint: String,
    source_checkpoint_id: Uuid,
    source_checkpoint_fingerprint: String,
    parked_checkpoint_id: Uuid,
    parked_checkpoint_fingerprint: String,
    protected_parked_checkpoint: serde_json::Value,
    scope: AiScope,
    target_id: String,
    semantic_catalog_fingerprint: String,
    operation_fingerprint: String,
    target_schema_fingerprint: String,
    capability_fingerprint: String,
    plan_fingerprint: String,
    compiled_descriptor_fingerprint: String,
    operation_name: String,
    operation_document_hash: String,
    result_projection_fingerprint: String,
    disclosure_schema_fingerprint: String,
    variables_fingerprint: String,
    condition_fingerprint: String,
    waiter_fingerprint: String,
    protected_request: serde_json::Value,
    cursor_fingerprint: String,
    protected_cursor: serde_json::Value,
    maximum_events: i64,
    expires_at: i64,
    provider_call_key: String,
    provider_call_id: String,
    provider_kind: String,
    provider_model: String,
    provider_response_id: Option<String>,
    budget_reservation_id: Uuid,
    tool_id: String,
    tool_fingerprint: String,
    provider_tool_id: Option<String>,
    provider_tool_fingerprint: Option<String>,
    protected_arguments: serde_json::Value,
    argument_hash: String,
    correlation_id: String,
    causation_id: String,
    authorization_policy_version: String,
    authorization_state_digest: String,
    provider_turn_index: i64,
    tool_step_index: i64,
    expected_owner_principal_kind: String,
    expected_owner_subject: String,
}

#[async_trait]
impl crate::AiAgentCheckpointAdopter for AiSubscriptionCheckpointAdopter {
    async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError> {
        // The fallback's own admission runs inside the version bracket.
        self.waits
            .admit_bracketed(lease, || self.fallback.admit_subscription_results(lease))
            .await
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        if self.waits.adoption_egress_denied_closed(lease).await? {
            return Ok(true);
        }
        self.fallback
            .subscription_adoption_egress_denied_closed(lease)
            .await
    }

    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        match self.waits.adopt_wait(lease, checkpoint_id).await? {
            Some(adopted) => Ok(Some(adopted)),
            None => self.fallback.adopt_tool_batch(lease).await,
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.waits.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind == "subscription_wait_adopted" {
            self.waits.consume_wait_adoption(lease, checkpoint_id).await
        } else {
            self.fallback
                .consume_before_provider(lease, checkpoint_id)
                .await
        }
    }
}

#[async_trait]
impl crate::AiAgentSupervisedCheckpointControl for AiSupervisedSubscriptionCheckpointControl {
    async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError> {
        // The fallback's own admission runs inside the version bracket.
        self.waits
            .admit_bracketed(lease, || self.fallback.admit_subscription_results(lease))
            .await
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        if self.waits.adoption_egress_denied_closed(lease).await? {
            return Ok(true);
        }
        self.fallback
            .subscription_adoption_egress_denied_closed(lease)
            .await
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedSupervisedToolBatch>, AiError> {
        self.fallback.adopt(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.fallback.consume(lease, adopted).await
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedAutomaticMutationBatch>, AiError> {
        self.fallback.adopt_automatic(lease).await
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.fallback.consume_automatic(lease, adopted).await
    }

    async fn adopt_subscription(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        self.waits.adopt_wait(lease, checkpoint_id).await
    }

    async fn consume_subscription(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.waits
            .consume_wait_adoption(lease, adopted.checkpoint_id())
            .await
    }
}

/// Result error for queuing a subscription wait outcome, keeping an audited
/// egress denial distinct from audit-sink, persistence, or pre-decision errors
/// that happen to surface [`AiError::EgressDenied`].
enum OutcomeQueueError {
    AuditedEgressDenied,
    Other(AiError),
}

impl From<AiError> for OutcomeQueueError {
    fn from(error: AiError) -> Self {
        Self::Other(error)
    }
}

/// Whether `error` reports a removed or replaced subscription capability.
fn capability_is_stale(error: &AiError) -> bool {
    matches!(error, AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_STALE)
}

/// Terminal close reason for a wait-worker refusal, or `None` when the error
/// must remain unhandled by `close_refused`.
///
/// Only audited egress decisions close as `subscription_egress_denied`, via
/// [`OutcomeQueueError::AuditedEgressDenied`]; an arbitrary
/// [`AiError::EgressDenied`] from an audit sink or pre-decision step is never
/// mapped here.
fn refusal_close_reason(error: &AiError) -> Option<&'static str> {
    if capability_is_stale(error) {
        Some("capability_stale")
    } else if matches!(
        error,
        AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed
    ) {
        Some("subscription_authority_revoked")
    } else {
        None
    }
}

fn enforce_size(value: &serde_json::Value, maximum: usize) -> Result<(), AiError> {
    if serde_json::to_vec(value)
        .map_err(|_| AiError::PersistenceFailed)?
        .len()
        > maximum
    {
        return Err(AiError::InvalidInput(
            "subscription wait protected state exceeds deployment limit".to_owned(),
        ));
    }
    Ok(())
}

fn validate_claimed_waiter(
    waiter: &AiSubscriptionWaiterRecord,
    claim: &AiSubscriptionWaitClaim,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if waiter.id != claim.waiter_id.0
        || waiter.run_id != claim.run_id.0
        || waiter.state != "claimed"
        || waiter.claim_owner.as_deref() != Some(claim.worker_id.as_str())
        || waiter.claim_generation != claim.claim_generation
        || waiter.claim_expires_at != Some(claim.claim_expires_at.unix_timestamp())
        || waiter
            .claim_expires_at
            .is_none_or(|expires| expires <= now.unix_timestamp())
        || waiter.row_version != claim.row_version
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

struct WaiterClaimAttemptState {
    observed_version: i64,
    observed_state: String,
    attempted_quarantine: bool,
}

#[derive(Clone, Copy, Debug)]
struct WaiterFailureState {
    last_warned_at: i64,
    audited_kinds: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateFailureRecordOutcome {
    AlreadyProgressed,
    RecordedFailureTransition,
    RotatedRepeatFailure {
        previous_rotation_stamp: Option<i64>,
    },
}

/// Single unified ordering key across unrotated waiting, expired claimed, and
/// rotated waiting candidates.
///
/// Freshly timed-out waiting rows (`expires_at <= now_unix` whose rotation
/// stamp predates `expires_at`) sort first so timeout processing is never
/// starved; if such a row fails after `expires_at`, its rotation stamp moves
/// to `now_unix >= expires_at` so it yields back into fair rotation.
/// Otherwise all rows share one `(updated_at, row_version, rotated_tiebreak,
/// id)` order so rotated waiters advance ahead of busier peers as `updated_at`
/// or `row_version` progresses.
fn candidate_sort_key(
    waiter: &AiSubscriptionWaiterRecord,
    now_unix: i64,
) -> (bool, i64, i64, u8, Uuid) {
    let overdue_for_timeout = waiter.state == "waiting"
        && waiter.expires_at <= now_unix
        && waiter
            .claim_expires_at
            .is_none_or(|stamp| stamp < waiter.expires_at);
    let rotated_tiebreak = u8::from(waiter.state == "waiting" && waiter.claim_expires_at.is_some());
    (
        !overdue_for_timeout,
        waiter.updated_at,
        waiter.row_version,
        rotated_tiebreak,
        waiter.id,
    )
}

#[derive(Clone)]
struct FailedWaiterCandidate {
    waiter_id: Uuid,
    run_id: Uuid,
    observed_version: i64,
    observed_state: String,
    worker_id: String,
    now: OffsetDateTime,
    audit_action: &'static str,
    reason_code: &'static str,
    audit_on_kind_change: bool,
}

async fn quarantine_waiter_candidate(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    waiter: &AiSubscriptionWaiterRecord,
    run: Option<&AiRunRecord>,
    worker_id: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    let waiter_state = if run.is_some_and(|run| {
        AiRunState::from_persisted(&run.state).is_some_and(AiRunState::is_terminal)
    }) {
        "cancelled"
    } else {
        "recovery_required"
    };
    if !matches!(
        tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
            &waiter.id,
            waiter.row_version,
            waiter_exact_state(&waiter.state),
            UpdateAiSubscriptionWaiterRecordInput {
                state: Some(waiter_state.to_owned()),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if let Some(run) = run
        && run.state == AiRunState::WaitingSubscription.as_str()
    {
        if !matches!(
            tx.compare_and_swap::<AiRunRecord>(
                &run.id,
                run.row_version,
                exact_state(&run.state),
                UpdateAiRunRecordInput {
                    state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                    next_attempt_at: Some(None),
                    error_code: Some(Some("subscription_wait_graph_invalid".to_owned())),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        // Reconcile per-principal triage state when the owning session row is
        // present so a deferred `PendingTurnEnd` settle or settled marker never
        // stays stuck behind a quarantined subscription-wait run.
        if let Some(session) = tx
            .find_by_id::<AiSessionRecord>(&run.session_id)
            .await
            .map_err(OrmPublicError::from)?
        {
            crate::orm_support::heap_future(|| {
                crate::orm_session_triage::on_run_terminal(
                    tx,
                    &session,
                    run.id,
                    AiRunState::RecoveryRequired,
                    now,
                )
            })
            .await?;
        }
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.subscription_wait.claim_quarantined".to_owned(),
        resource_kind: "ai_subscription_waiter".to_owned(),
        resource_reference: waiter.id.to_string(),
        outcome: waiter_state.to_owned(),
        reason_code: "subscription_wait_graph_invalid".to_owned(),
        correlation_id: waiter.run_id.to_string(),
        causation_id: Some(waiter.id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

fn waiter_exact_state(state: &str) -> AiSubscriptionWaiterRecordWhereInput {
    AiSubscriptionWaiterRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn tool_call_exact_state(state: &str) -> AiToolCallRecordWhereInput {
    AiToolCallRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn run_step_row_version_only() -> AiRunStepRecordWhereInput {
    AiRunStepRecordWhereInput::default()
}

fn condition_matches(
    root_field: &str,
    condition: Option<&AiGraphqlSubscriptionCondition>,
    data: &Value,
) -> Result<bool, AiError> {
    let Some(condition) = condition else {
        return Ok(true);
    };
    let root = data
        .as_object()
        .and_then(|object| object.get(root_field))
        .and_then(Value::as_object)
        .ok_or(AiError::ToolExecutionFailed)?;
    let actual = root
        .get(&condition.field)
        .ok_or(AiError::ToolExecutionFailed)?;
    let operator = serde_json::to_value(condition.operator)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(AiError::ToolExecutionFailed)?;
    match operator.as_str() {
        "equal" => Ok(actual == &condition.value),
        "not_equal" => Ok(actual != &condition.value),
        "less_than" => ordered_json(actual, &condition.value).map(|order| order.is_lt()),
        "less_than_or_equal" => ordered_json(actual, &condition.value).map(|order| !order.is_gt()),
        "greater_than" => ordered_json(actual, &condition.value).map(|order| order.is_gt()),
        "greater_than_or_equal" => {
            ordered_json(actual, &condition.value).map(|order| !order.is_lt())
        }
        _ => Err(AiError::ToolExecutionFailed),
    }
}

fn ordered_json(left: &Value, right: &Value) -> Result<std::cmp::Ordering, AiError> {
    match (left, right) {
        (Value::String(left), Value::String(right)) => Ok(left.cmp(right)),
        (Value::Number(left), Value::Number(right)) => {
            let left = exact_json_decimal(left)?;
            let right = exact_json_decimal(right)?;
            Ok(left.cmp(&right))
        }
        _ => Err(AiError::ToolExecutionFailed),
    }
}

fn exact_json_decimal(number: &serde_json::Number) -> Result<Decimal, AiError> {
    let value = number.to_string();
    value
        .parse::<Decimal>()
        .or_else(|_| Decimal::from_scientific(&value))
        .map_err(|_| AiError::ToolExecutionFailed)
}

fn valid_fingerprint(value: &str) -> bool {
    value.len() == MAXIMUM_SAFE_FINGERPRINT_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn map_source(error: crate::AiSubscriptionSourceError) -> AiError {
    match error {
        crate::AiSubscriptionSourceError::Authorization => AiError::Forbidden,
        crate::AiSubscriptionSourceError::ResetRequired => AiError::ToolExecutionFailed,
        crate::AiSubscriptionSourceError::InvalidPosition
        | crate::AiSubscriptionSourceError::InvalidEvent
        | crate::AiSubscriptionSourceError::LimitExceeded => {
            AiError::InvalidInput("subscription source returned invalid bounded state".to_owned())
        }
        crate::AiSubscriptionSourceError::Unavailable => AiError::ToolExecutionFailed,
    }
}

fn source_state_is_invalid(error: &crate::AiSubscriptionSourceError) -> bool {
    matches!(
        error,
        crate::AiSubscriptionSourceError::InvalidPosition
            | crate::AiSubscriptionSourceError::InvalidEvent
            | crate::AiSubscriptionSourceError::LimitExceeded
    )
}

fn valid_provider_snapshot(
    provider: &ProtectedProviderResult,
    continuation: &ModelContinuation,
) -> bool {
    if provider.events.is_empty()
        || provider.events.len() > 16_384
        || provider.usage.runs != 1
        || provider.cached_input_tokens > provider.usage.input_tokens
        || provider.builtin_usage.total_calls() > provider.usage.tool_units
        || provider
            .previous_response_id
            .as_ref()
            .is_some_and(|reference| reference.is_empty() || reference.len() > 1_024)
    {
        return false;
    }
    match continuation {
        ModelContinuation::ProviderResponse { response_id } => {
            provider.provider_response_id.as_deref() == Some(response_id)
        }
        ModelContinuation::StatelessConversation { .. } => provider.provider_response_id.is_none(),
    }
}

#[cfg(all(test, feature = "sqlite"))]
pub(crate) use tests::BrokeredReplayFixture;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, VecDeque};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use agql_auth::{
        AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
        SessionContext,
    };
    use futures::stream;
    #[cfg(feature = "sqlite")]
    use graphql_orm::graphql::orm::ApplyOptions;
    use graphql_orm::graphql::orm::{
        GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
        GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
        GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
        GraphqlSemanticTypeKind, GraphqlSemanticTypeRef, GraphqlSubscriptionConditionField,
        GraphqlSubscriptionConditionOperator, GraphqlSubscriptionObservationDescriptor,
        GraphqlSubscriptionReplayMode, OrmSchemaModule,
    };

    use super::*;
    #[cfg(feature = "sqlite")]
    use crate::{AiProviderSessionBindingRecord, AiSessionRetentionService};

    const TEST_NOW: i64 = 1_900_000_000;

    struct TestPrincipalResolver {
        principal: AuthPrincipal,
        active: Arc<AtomicBool>,
        clock: Arc<FixedClock>,
    }

    #[async_trait]
    impl CurrentPrincipalResolver for TestPrincipalResolver {
        async fn resolve(
            &self,
            reference: &PrincipalReference,
        ) -> agql_auth::AuthResult<ResolvedPrincipal> {
            if !self.active.load(Ordering::SeqCst) {
                return Err(agql_auth::AuthError::Forbidden);
            }
            ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
        }
    }

    struct TestAccess(Arc<AtomicBool>);

    #[async_trait]
    impl crate::AiAccessPolicy for TestAccess {
        async fn can_access_scope(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiSessionAction,
        ) -> crate::AiAccessDecision {
            if self.0.load(Ordering::SeqCst) {
                crate::AiAccessDecision::allow("subscription-wait-test", "v1")
            } else {
                crate::AiAccessDecision::deny("revoked", "v1")
            }
        }

        async fn can_access_session(
            &self,
            _principal: &AuthPrincipal,
            _session_id: AiSessionId,
            _action: AiSessionAction,
        ) -> crate::AiAccessDecision {
            if self.0.load(Ordering::SeqCst) {
                crate::AiAccessDecision::allow("subscription-wait-test", "v1")
            } else {
                crate::AiAccessDecision::deny("revoked", "v1")
            }
        }
    }

    struct TestContextFactory;

    #[async_trait]
    impl crate::GraphqlRequestContextFactory for TestContextFactory {
        async fn build(
            &self,
            _principal: &ResolvedPrincipal,
            _target: &crate::GraphqlExecutionTarget,
            _request: &ToolGraphqlRequest,
        ) -> Result<crate::GraphqlRequestContext, crate::ToolExecutionError> {
            Ok(crate::GraphqlRequestContext::new(()))
        }
    }

    struct TestGraphqlExecutor;

    #[async_trait]
    impl crate::AuthenticatedGraphqlExecutor for TestGraphqlExecutor {
        async fn execute(
            &self,
            _context: crate::GraphqlRequestContext,
            _request: ToolGraphqlRequest,
        ) -> Result<crate::ToolGraphqlResponse, crate::ToolExecutionError> {
            Err(crate::ToolExecutionError::Execution)
        }
    }

    struct TestToolPolicy;

    #[async_trait]
    impl crate::AiToolAuthorizationPolicy for TestToolPolicy {
        async fn authorize(
            &self,
            principal: &ResolvedPrincipal,
            _scope: &AiScope,
            _descriptor: &AiToolDescriptor,
            _variables: &Value,
        ) -> crate::AiToolAuthorizationDecision {
            crate::AiToolAuthorizationDecision::allow(
                "subscription-wait-test",
                "tool-policy-v1",
                format!("auth:{}", principal.principal().subject()),
            )
        }
    }

    struct TestEgress;

    #[async_trait]
    impl crate::AiEgressPolicy for TestEgress {
        async fn authorize(
            &self,
            principal: &ResolvedPrincipal,
            manifest: &AiEgressManifest,
        ) -> crate::AiEgressDecision {
            crate::AiEgressDecision::allow(
                manifest,
                "subscription-egress-v1",
                principal.principal().subject(),
            )
        }
    }

    struct TestEgressAudit;

    #[async_trait]
    impl AiEgressDecisionAudit for TestEgressAudit {
        async fn record(
            &self,
            _manifest: &AiEgressManifest,
            _decision: &crate::AiEgressDecision,
        ) -> Result<(), AiError> {
            Ok(())
        }
    }

    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    struct TestProviderSessions {
        database: Database<AiOrmBackend>,
        parks: AtomicUsize,
        confirmations: AtomicUsize,
        cleanup_requests: AtomicUsize,
        invalidate_registration_after_park: AtomicBool,
    }

    #[cfg(feature = "sqlite")]
    struct EmptySupervisedCheckpointControl;

    #[cfg(feature = "sqlite")]
    #[async_trait]
    impl crate::AiAgentSupervisedCheckpointControl for EmptySupervisedCheckpointControl {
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
        ) -> Result<Option<crate::AiAdoptedSupervisedToolBatch>, AiError> {
            Ok(None)
        }

        async fn consume(
            &self,
            _lease: &AiRunLease,
            _adopted: &crate::AiAdoptedSupervisedToolBatch,
        ) -> Result<AiRunLease, AiError> {
            Err(AiError::Conflict)
        }
    }

    #[async_trait]
    impl crate::AiProviderSessionService for TestProviderSessions {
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
            Err(AiError::RuntimeNotReady)
        }

        async fn claim_for_run(
            &self,
            _lease: &AiRunLease,
            _expected: &crate::AiProviderSessionDescriptor,
            _expected_transcript_fingerprint: &str,
        ) -> Result<crate::AiProviderSessionClaim, AiError> {
            Err(AiError::RuntimeNotReady)
        }

        async fn open_for_run(
            &self,
            _lease: &AiRunLease,
            _claim: &crate::AiProviderSessionClaim,
        ) -> Result<crate::AiOpenedProviderSession, AiError> {
            Err(AiError::RuntimeNotReady)
        }

        async fn heartbeat(
            &self,
            _lease: &AiRunLease,
            _claim: &crate::AiProviderSessionClaim,
        ) -> Result<crate::AiProviderSessionClaim, AiError> {
            Err(AiError::RuntimeNotReady)
        }

        async fn park_for_wait(
            &self,
            _lease: &AiRunLease,
            request: crate::AiProviderSessionWaitParkRequest,
        ) -> Result<crate::AiProviderSessionParkedWait, AiError> {
            self.parks.fetch_add(1, Ordering::SeqCst);
            if self
                .invalidate_registration_after_park
                .swap(false, Ordering::SeqCst)
            {
                AiRunRecord::update_by_id(
                    &self.database,
                    &request.claim.run_id.0,
                    UpdateAiRunRecordInput {
                        state: Some(AiRunState::Failed.as_str().to_owned()),
                        error_code: Some(Some("test_registration_race".to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|_| AiError::PersistenceFailed)?;
            }
            Ok(crate::AiProviderSessionParkedWait {
                binding_id: request.claim.binding_id,
                session_id: request.claim.session_id,
                source_run_id: request.claim.run_id,
                source_attempt_id: request.claim.attempt_id,
                source_run_lease_generation: request.claim.run_lease_generation,
                source_binding_claim_generation: request.claim.binding_claim_generation,
                park_generation: 1,
                wait: request.wait,
                source_checkpoint_id: request.source_checkpoint_id,
                source_checkpoint_fingerprint: request.source_checkpoint_fingerprint,
                continuation_fingerprint: request.continuation_fingerprint,
                binding_row_version: request.claim.binding_row_version + 1,
            })
        }

        async fn confirm_parked_wait(
            &self,
            _parked: &crate::AiProviderSessionParkedWait,
        ) -> Result<(), AiError> {
            self.confirmations.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn require_parked_wait_cleanup(
            &self,
            _parked: &crate::AiProviderSessionParkedWait,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            self.cleanup_requests.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn require_wait_handoff_cleanup(
            &self,
            _request: &crate::AiProviderSessionWaitParkRequest,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            self.cleanup_requests.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn commit_turn(
            &self,
            _lease: &AiRunLease,
            _claim: &crate::AiProviderSessionClaim,
            _commit: crate::AiProviderSessionCommit,
        ) -> Result<crate::AiProviderSessionBindingView, AiError> {
            Err(AiError::RuntimeNotReady)
        }

        async fn require_cleanup(
            &self,
            _claim: &crate::AiProviderSessionClaim,
            _reason_code: &str,
        ) -> Result<(), AiError> {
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
            _policy: &AiContentProtectionPolicy,
        ) -> Result<crate::AiProviderSessionDeletionRequest, AiError> {
            Err(AiError::RuntimeNotReady)
        }

        async fn complete_cleanup(
            &self,
            _claim: &crate::AiProviderSessionCleanupClaim,
            _proof: crate::AiProviderSessionAbsenceProof,
        ) -> Result<(), AiError> {
            Err(AiError::RuntimeNotReady)
        }

        async fn schedule_cleanup_retry(
            &self,
            _claim: &crate::AiProviderSessionCleanupClaim,
            _delay: Duration,
            _reason_code: &str,
        ) -> Result<(), AiError> {
            Err(AiError::RuntimeNotReady)
        }
    }

    struct TestProtection;

    #[async_trait]
    impl crate::AiContentProtectionPolicyResolver for TestProtection {
        async fn resolve(
            &self,
            _principal: &AuthPrincipal,
            scope: &AiScope,
        ) -> Result<AiContentProtectionPolicy, AiError> {
            Ok(AiContentProtectionPolicy {
                scope: scope.clone(),
                mode: crate::AiContentProtectionMode::DatabaseManaged,
                key_policy_reference: None,
                version: 1,
                ready: true,
            })
        }
    }

    struct TestRules(crate::AiResolvedRuleSet);

    #[async_trait]
    impl AiRulePolicyService for TestRules {
        async fn policy(
            &self,
            _principal: &AuthPrincipal,
            _scope: AiScope,
        ) -> Result<Option<crate::AiRulePolicyView>, AiError> {
            Ok(None)
        }

        async fn set_policy(
            &self,
            _principal: &AuthPrincipal,
            _input: crate::SetAiRulePolicyInput,
        ) -> Result<crate::AiRulePolicyView, AiError> {
            Err(AiError::Forbidden)
        }

        async fn resolve_for_run(
            &self,
            _principal: &AuthPrincipal,
            target_scope: AiScope,
        ) -> Result<crate::AiResolvedRuleSet, AiError> {
            if target_scope != *self.0.target_scope() {
                return Err(AiError::Forbidden);
            }
            Ok(self.0.clone())
        }
    }

    #[derive(Clone)]
    struct TestReplaySource {
        items: Arc<
            Mutex<
                VecDeque<
                    Result<AiReplayableSubscriptionSourceItem, crate::AiSubscriptionSourceError>,
                >,
            >,
        >,
        opened_positions: Arc<Mutex<Vec<String>>>,
        captured_requests: Arc<Mutex<Vec<ToolGraphqlRequest>>>,
    }

    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    impl TestReplaySource {
        fn push(&self, item: AiReplayableSubscriptionSourceItem) {
            self.items
                .lock()
                .expect("source queue lock")
                .push_back(Ok(item));
        }
    }

    #[async_trait]
    impl crate::AiReplayableSubscriptionSource for TestReplaySource {
        async fn capture_position(
            &self,
            _principal: &ResolvedPrincipal,
            request: &ToolGraphqlRequest,
        ) -> Result<AiSubscriptionReplayPosition, crate::AiSubscriptionSourceError> {
            self.captured_requests
                .lock()
                .expect("captured requests lock")
                .push(request.clone());
            AiSubscriptionReplayPosition::new(json!({"sequence": 0}), json!({"head": 0}))
        }

        async fn open(
            &self,
            _principal: &ResolvedPrincipal,
            request: AiReplayableSubscriptionOpenRequest,
        ) -> Result<crate::AiReplayableSubscriptionStream, crate::AiSubscriptionSourceError>
        {
            self.opened_positions
                .lock()
                .expect("opened positions lock")
                .push(request.position().fingerprint().to_owned());
            let item = self.items.lock().expect("source queue lock").pop_front();
            Ok(Box::pin(stream::iter(item)))
        }

        async fn authorize_event(
            &self,
            _principal: &ResolvedPrincipal,
            _request: &ToolGraphqlRequest,
            event: &AiReplayableSubscriptionEvent,
        ) -> Result<crate::ToolGraphqlResponse, crate::AiSubscriptionSourceError> {
            Ok(crate::ToolGraphqlResponse {
                data: event.data().clone(),
                error_codes: Vec::new(),
                application_audit_ref: Some("subscription-source-test".to_owned()),
            })
        }
    }

    fn test_principal() -> AuthPrincipal {
        AuthPrincipal::from(
            AuthUser::new("subscription-owner".to_owned(), Uuid::from_u128(61))
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    tenant_id: Some("tenant-subscription".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        )
    }

    fn test_semantics() -> GraphqlSemanticCatalog {
        let scalar = |name: &str| GraphqlSemanticFieldMetadata {
            field_name: name.to_owned(),
            description: format!("Reviewed public {name}."),
            type_ref: GraphqlSemanticTypeRef::named(
                "String",
                GraphqlSemanticTypeKind::Scalar,
                false,
            ),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: true,
        };
        let entity = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Parent".to_owned(),
            description: "One reviewed parent event.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![scalar("id"), scalar("name")].into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "ParentChanged",
            "Observe reviewed parent changes.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".to_owned(),
                description: "Optional parent identity.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ID",
                    GraphqlSemanticTypeKind::Scalar,
                    true,
                ),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("subscription operation semantics")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: vec![GraphqlSubscriptionConditionField {
                field_name: "id".to_owned(),
                operators: vec![GraphqlSubscriptionConditionOperator::Equal],
            }],
        })
        .expect("replayable subscription semantics");
        GraphqlSemanticCatalog::compose_with_custom(
            [entity],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("subscription semantic catalog")
    }

    fn test_rules(scope: AiScope) -> crate::AiResolvedRuleSet {
        crate::AiResolvedRuleSet::new(
            scope,
            crate::AiRuleConstraints {
                enabled: true,
                maximum_classification: DataClassification::Internal,
                maximum_tool_maturity: ToolMaturity::ReadOnly,
                approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
                allowed_tool_fingerprints: None,
                allowed_provider_kinds: None,
                allowed_provider_capabilities: None,
                allow_provider_retention: true,
                allow_byok: false,
                budget: crate::AiRuleBudgetCeilings {
                    maximum_steps: Some(10),
                    maximum_duration_seconds: Some(3_600),
                    maximum_output_tokens: Some(1_000),
                    maximum_cost_microunits: Some(1_000),
                    maximum_provider_calls: Some(10),
                    maximum_tool_units: Some(10),
                    maximum_web_search_calls: Some(0),
                    maximum_image_units: Some(0),
                },
            },
            Vec::new(),
        )
        .expect("test rules")
    }

    fn test_rule_usage() -> AiRuleRunUsage {
        serde_json::from_value(json!({
            "startedAtUnix": TEST_NOW,
            "providerCalls": 1,
            "steps": 1,
            "outputTokens": 1,
            "costMicrounits": 0,
            "toolUnits": 0,
            "webSearchCalls": 0,
            "imageUnits": 0
        }))
        .expect("test rule usage")
    }

    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    struct WaitFixture {
        database: Database<AiOrmBackend>,
        service: Arc<OrmAiSubscriptionWaitService>,
        run_service: OrmAiRunService,
        runtime: Arc<crate::AiRuntime>,
        sources: Arc<AiReplayableSubscriptionSourceRegistry>,
        source: TestReplaySource,
        principal: AuthPrincipal,
        scope: AiScope,
        clock: Arc<FixedClock>,
        principal_active: Arc<AtomicBool>,
        access_allowed: Arc<AtomicBool>,
        capability_id: AiToolId,
        capability_fingerprint: String,
        provider_name: String,
        rules: crate::AiResolvedRuleSet,
        provider_sessions: Arc<TestProviderSessions>,
        semantics: GraphqlSemanticCatalog,
        capability_catalog: crate::AiGraphqlSubscriptionCapabilityCatalog,
        target_id: crate::GraphqlExecutionTargetId,
        broker: Arc<crate::AiCapabilityDiscoveryBroker>,
        broker_index: Arc<brokered_support::WaitCurrentIndex>,
        broker_allowed: Arc<AtomicBool>,
        broker_revoke_after_next: Arc<AtomicBool>,
        broker_version: Arc<std::sync::atomic::AtomicU64>,
        #[cfg(not(feature = "sqlite"))]
        _server: crate::durable_database::OwnedServer,
    }

    /// The finished SDL of the fixture's one replayable subscription.
    const WAIT_SDL: &str = "schema { query: Query, subscription: Subscription }\n\
                   type Query { health: Boolean! }\n\
                   type Subscription { ParentChanged(id: ID): Parent! }\n\
                   type Parent { id: String!, name: String! }";

    /// A runtime over `catalog`, or over no subscription capability at all,
    /// whose target policy admits the replayable subscriptions of `bound`.
    #[allow(clippy::too_many_arguments)]
    async fn subscription_runtime(
        database: &Database<AiOrmBackend>,
        principal: &AuthPrincipal,
        principal_active: &Arc<AtomicBool>,
        access_allowed: &Arc<AtomicBool>,
        clock: &Arc<FixedClock>,
        target_id: &crate::GraphqlExecutionTargetId,
        bound: &crate::AiGraphqlSubscriptionCapabilityCatalog,
        catalog: Option<&crate::AiGraphqlSubscriptionCapabilityCatalog>,
        maximum_classification: DataClassification,
    ) -> crate::AiRuntime {
        let mut tool_catalog = crate::AiToolCatalog::new();
        if let Some(catalog) = catalog {
            tool_catalog
                .register_subscription_capability_catalog(catalog)
                .expect("subscription catalog registers");
        }
        let mut generated_policy = crate::AiGeneratedGraphqlTargetPolicySet::new();
        generated_policy
            .bind(
                crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                    target_id.clone(),
                    bound.finished_schema_fingerprint(),
                    bound.semantic_catalog_fingerprint(),
                )
                .expect("target binding")
                .allow_replayable_subscriptions(),
            )
            .expect("target policy binds");
        let mut targets = crate::GraphqlExecutionTargetRegistry::new();
        targets
            .register(crate::GraphqlExecutionTarget {
                id: target_id.clone(),
                class: crate::GraphqlExecutionTargetClass::Local,
                audience: None,
                resource_type: None,
                resource_id: None,
                schema_fingerprint: bound.finished_schema_fingerprint().to_owned(),
            })
            .expect("target registers");
        let runtime = crate::AiRuntime::builder()
            .principal_resolver(Arc::new(TestPrincipalResolver {
                principal: principal.clone(),
                active: principal_active.clone(),
                clock: clock.clone(),
            }))
            .access_policy(Arc::new(TestAccess(access_allowed.clone())))
            .tool_authorization_policy(Arc::new(TestToolPolicy))
            .request_context_factory(Arc::new(TestContextFactory))
            .graphql_executor(Arc::new(TestGraphqlExecutor))
            .graphql_targets(targets)
            .egress_policy(Arc::new(TestEgress))
            .deployment_egress(crate::AiDeploymentEgressBoundary {
                allowed_destination_trust: BTreeSet::from([crate::AiDestinationTrust::Local]),
                allowed_capabilities: BTreeSet::from([crate::AiEgressCapability::ToolResult]),
                maximum_classification,
                maximum_bytes: 64 * 1024,
                maximum_attachments: 0,
            })
            .maximum_tool_maturity(ToolMaturity::ReadOnly)
            .generated_graphql_target_policy(generated_policy)
            .tool_catalog(tool_catalog)
            .secret_store(Arc::new(crate::EnvironmentSecretStore::new()))
            .content_protection_policy_resolver(Arc::new(TestProtection))
            .content_protector(Arc::new(crate::DatabaseManagedContentProtector))
            .build()
            .expect("subscription runtime builds");
        runtime
            .start_gate()
            .open(&crate::orm_runtime_recovery::open_test_epoch(database).await)
            .expect("runtime opens");
        runtime
    }

    async fn wait_fixture() -> WaitFixture {
        wait_fixture_with_limits(AiSubscriptionWaitLimits::default()).await
    }

    async fn wait_fixture_with_limits(limits: AiSubscriptionWaitLimits) -> WaitFixture {
        #[cfg(feature = "sqlite")]
        let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("subscription-wait SQLite opens");
        #[cfg(not(feature = "sqlite"))]
        let (server, database) = crate::durable_database::owned_database()
            .await
            .expect("owned database is required for subscription-wait parity");
        let module = crate::AiSchemaModule;
        let migration = database
            .schema()
            .plan_migration_to_entities(
                "subscription-wait-test-v1",
                "durable subscription wait behavioral test",
                module.entities(),
            )
            .await
            .expect("AI schema plans");
        #[cfg(feature = "sqlite")]
        database
            .schema()
            .apply_migration(&migration, ApplyOptions::default())
            .await
            .expect("AI schema applies");
        #[cfg(not(feature = "sqlite"))]
        crate::durable_database::apply_parity_migration(&server, &database, &migration).await;
        crate::orm_runtime_recovery::open_test_epoch(&database).await;
        let now = OffsetDateTime::from_unix_timestamp(TEST_NOW).expect("test timestamp");
        let clock = Arc::new(FixedClock::new(now));
        let principal = test_principal();
        let scope = AiScope::new("workspace", "subscription-workspace")
            .with_tenant_id("tenant-subscription");
        let rules = test_rules(scope.clone());
        wait_fixture_on(
            database,
            principal,
            scope,
            clock,
            rules,
            Arc::new(TestEgressAudit),
            limits,
            #[cfg(not(feature = "sqlite"))]
            server,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn wait_fixture_on(
        database: Database<AiOrmBackend>,
        principal: AuthPrincipal,
        scope: AiScope,
        clock: Arc<FixedClock>,
        rules: crate::AiResolvedRuleSet,
        audit: Arc<dyn AiEgressDecisionAudit>,
        limits: AiSubscriptionWaitLimits,
        #[cfg(not(feature = "sqlite"))] server: crate::durable_database::OwnedServer,
    ) -> WaitFixture {
        let principal_active = Arc::new(AtomicBool::new(true));
        let access_allowed = Arc::new(AtomicBool::new(true));
        let semantics = test_semantics();
        let target_id =
            crate::GraphqlExecutionTargetId::parse("subscription.graphql").expect("target ID");
        let sdl = WAIT_SDL;
        let capability_catalog = crate::AiGraphqlSubscriptionCapabilityCatalog::compile(
            "subscription-test",
            target_id.clone(),
            sdl,
            &semantics,
            crate::AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("subscription capabilities compile");
        let capability = capability_catalog
            .capabilities()
            .next()
            .expect("subscription capability")
            .clone();
        let plan = json!({
            "arguments": {"id": "wanted"},
            "fields": {"id": true, "name": true},
            "relationships": {},
            "condition": {"field": "id", "operator": "equal", "value": "wanted"},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let compiled = capability
            .compile(plan.clone())
            .expect("subscription plan compiles");
        let operation_fingerprint = compiled
            .descriptor()
            .graphql_contract
            .as_ref()
            .and_then(crate::GraphqlOperationContract::semantic_operation)
            .expect("semantic operation binding")
            .operation_fingerprint()
            .to_owned();
        let source = TestReplaySource {
            items: Arc::new(Mutex::new(VecDeque::new())),
            opened_positions: Arc::new(Mutex::new(Vec::new())),
            captured_requests: Arc::new(Mutex::new(Vec::new())),
        };
        let source_descriptor = crate::AiReplayableSubscriptionSourceDescriptor::new(
            "subscription-test-source",
            "v1",
            target_id.clone(),
            operation_fingerprint,
        )
        .expect("source descriptor");
        let mut sources = crate::AiReplayableSubscriptionSourceRegistry::new();
        sources
            .register(source_descriptor, Arc::new(source.clone()))
            .expect("source registers");
        let mut tool_catalog = crate::AiToolCatalog::new();
        tool_catalog
            .register_subscription_capability_catalog(&capability_catalog)
            .expect("subscription catalog registers");
        let provider_name = "parent_changed".to_owned();
        let definition = tool_catalog
            .subscription_capability_model_definition(capability.id(), provider_name.clone())
            .expect("provider model definition");
        let runtime = subscription_runtime(
            &database,
            &principal,
            &principal_active,
            &access_allowed,
            &clock,
            &target_id,
            &capability_catalog,
            Some(&capability_catalog),
            DataClassification::Internal,
        )
        .await;
        let run_service = OrmAiRunService::new(
            database.clone(),
            clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
                .expect("run limits"),
        );
        let provider_sessions = Arc::new(TestProviderSessions {
            database: database.clone(),
            parks: AtomicUsize::new(0),
            confirmations: AtomicUsize::new(0),
            cleanup_requests: AtomicUsize::new(0),
            invalidate_registration_after_park: AtomicBool::new(false),
        });
        let runtime = Arc::new(runtime);
        let sources = Arc::new(sources);
        let broker_index = Arc::new(brokered_support::WaitCurrentIndex::compiled(
            &target_id,
            &semantics,
            &capability_catalog,
        ));
        let broker_allowed = Arc::new(AtomicBool::new(true));
        let broker_revoke_after_next = Arc::new(AtomicBool::new(false));
        let broker_version = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let broker = Arc::new(
            crate::AiCapabilityDiscoveryBroker::new(
                Arc::new(TestPrincipalResolver {
                    principal: principal.clone(),
                    active: principal_active.clone(),
                    clock: clock.clone(),
                }),
                broker_index.clone(),
                Arc::new(brokered_support::WaitBrokerAuthority {
                    allowed: broker_allowed.clone(),
                    revoke_after_next: broker_revoke_after_next.clone(),
                    version: broker_version.clone(),
                }),
                clock.clone(),
                Duration::seconds(30),
            )
            .expect("broker")
            .with_revocation_version(Arc::new(
                brokered_support::WaitRevocationVersion(broker_version.clone()),
            )),
        );
        let service = Arc::new(
            OrmAiSubscriptionWaitService::new(
                run_service.clone(),
                runtime.clone(),
                sources.clone(),
                Arc::new(TestRules(rules.clone())),
                audit,
                clock.clone(),
                limits,
            )
            .with_provider_session_service(provider_sessions.clone())
            .with_capability_broker(broker.clone()),
        );
        WaitFixture {
            database,
            service,
            run_service,
            runtime,
            sources,
            source,
            principal,
            scope,
            clock,
            principal_active,
            access_allowed,
            capability_id: capability.id().clone(),
            capability_fingerprint: definition.fingerprint,
            provider_name,
            rules,
            provider_sessions,
            semantics,
            capability_catalog,
            target_id,
            broker,
            broker_index,
            broker_allowed,
            broker_revoke_after_next,
            broker_version,
            #[cfg(not(feature = "sqlite"))]
            _server: server,
        }
    }

    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    impl WaitFixture {
        fn service_with_limits(
            &self,
            limits: AiSubscriptionWaitLimits,
        ) -> OrmAiSubscriptionWaitService {
            OrmAiSubscriptionWaitService::new(
                self.run_service.clone(),
                self.runtime.clone(),
                self.sources.clone(),
                Arc::new(TestRules(self.rules.clone())),
                Arc::new(TestEgressAudit),
                self.clock.clone(),
                limits,
            )
            .with_provider_session_service(self.provider_sessions.clone())
        }
        async fn register(&self) -> AiRegisteredSubscriptionWait {
            self.register_mode(false)
                .await
                .expect("stateless wait registers")
        }

        async fn register_retained(&self) -> AiRegisteredSubscriptionWait {
            self.register_mode(true)
                .await
                .expect("retained wait registers")
        }

        async fn register_mode(
            &self,
            retained: bool,
        ) -> Result<AiRegisteredSubscriptionWait, AiError> {
            let lease = self.start_lease().await;
            let plan = json!({
                "arguments": {"id": "wanted"},
                "fields": {"id": true, "name": true},
                "relationships": {},
                "condition": {"field": "id", "operator": "equal", "value": "wanted"},
                "timeoutSeconds": 60,
                "maximumEvents": 2
            });
            let result = AiProviderCallResult::test_result(
                &lease,
                None,
                "subscription-response-1",
                vec![("subscription-call-1", self.capability_id.as_str(), plan)],
            )
            .test_with_tool_binding(
                0,
                self.provider_name.clone(),
                self.capability_fingerprint.clone(),
            );
            let result = if retained {
                result.test_with_provider_session_claim(crate::AiProviderSessionClaim {
                    binding_id: Uuid::new_v4(),
                    session_id: lease.session_id(),
                    run_id: lease.run_id(),
                    attempt_id: lease.attempt_id(),
                    run_lease_generation: lease.lease_generation(),
                    binding_claim_generation: 1,
                    binding_row_version: 1,
                    claim_expires_at: self.clock.now() + Duration::minutes(5),
                    through_message_sequence: 0,
                    transcript_fingerprint: "a".repeat(64),
                    principal_reference: lease.principal_reference().clone(),
                    descriptor: crate::AiProviderSessionDescriptor::new(
                        crate::ProviderKind::OpenAi,
                        "test-profile",
                        "coordinator-test-model",
                        "b".repeat(64),
                        "responses/v1",
                        "c".repeat(64),
                    )
                    .expect("provider-session descriptor"),
                })
            } else {
                result
            };
            self.register_result(
                &self.service,
                &self.rules,
                &lease,
                result,
                None,
                test_rule_usage(),
            )
            .await
        }

        /// A started run lease of a fresh active session.
        async fn start_lease(&self) -> AiRunLease {
            let session_id = AiSessionId::new();
            let run_id = crate::AiRunId::new();
            let input_message_id = Uuid::new_v4();
            AiSessionRecord::insert(
                &self.database,
                CreateAiSessionRecordInput {
                    execution_selection: None,
                    id: session_id.0,
                    owner_principal_kind: "user".to_owned(),
                    owner_subject: self.principal.subject().to_owned(),
                    tenant_id: self.scope.tenant_id.clone(),
                    scope_kind: self.scope.kind.clone(),
                    scope_id: self.scope.id.clone(),
                    title: "Subscription wait test".to_owned(),
                    title_revision: 0,
                    title_source: "default".to_owned(),
                    state: "active".to_owned(),
                    stream_head: 0,
                    message_head: 0,
                    last_activity_at: self.clock.now().unix_timestamp(),
                    archived_at: None,
                    deleted_at: None,
                },
            )
            .await
            .expect("test session inserts");
            AiRunRecord::insert(
                &self.database,
                CreateAiRunRecordInput {
                    recovery_epoch_id: None,
                    execution_selection: None,
                    id: run_id.0,
                    session_id: session_id.0,
                    input_message_id,
                    principal_reference: serde_json::to_value(self.principal.reference())
                        .expect("principal reference serializes"),
                    state: AiRunState::Queued.as_str().to_owned(),
                    attempt_id: None,
                    lease_owner: None,
                    lease_generation: 0,
                    lease_expires_at: None,
                    lease_heartbeat_at: None,
                    retry_count: 0,
                    next_attempt_at: Some(self.clock.now().unix_timestamp()),
                    error_code: None,
                    latest_checkpoint_id: None,
                    cancellation_request_id: None,
                    cancellation_requested_at: None,
                    recovery_examined_at: 0,
                },
            )
            .await
            .expect("test run inserts");
            let lease = self
                .run_service
                .claim_next("subscription-registration-worker")
                .await
                .expect("run claim succeeds")
                .expect("queued run exists");
            self.run_service.start(&lease).await.expect("run starts")
        }

        /// Settles `result` as the persisted provider turn of `lease` and
        /// registers its one call through `service`.
        async fn register_result(
            &self,
            service: &OrmAiSubscriptionWaitService,
            rules: &crate::AiResolvedRuleSet,
            lease: &AiRunLease,
            result: AiProviderCallResult,
            delivery: Option<crate::AiCapabilityDeliveryTurn>,
            usage: AiRuleRunUsage,
        ) -> Result<AiRegisteredSubscriptionWait, AiError> {
            let budget = AiBudgetReservationRecord::insert(
                &self.database,
                CreateAiBudgetReservationRecordInput {
                    budget_counter_ids: json!([]),
                    scope_kind: self.scope.kind.clone(),
                    scope_id: self.scope.id.clone(),
                    tenant_id: self.scope.tenant_id.clone(),
                    principal_kind: "user".to_owned(),
                    principal_subject: self.principal.subject().to_owned(),
                    session_id: lease.session_id().0,
                    run_id: lease.run_id().0,
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    provider_kind: result.provider_kind().as_str().to_owned(),
                    provider_model: result.provider_model().to_owned(),
                    reasoning_effort: result.reasoning_effort().as_str().to_owned(),
                    pricing_policy_version: "subscription-pricing-v1".to_owned(),
                    reserved_input_tokens: 1,
                    reserved_output_tokens: 1,
                    reserved_tool_units: 1,
                    reserved_image_units: 0,
                    reserved_cost_microunits: 1,
                    reserved_runs: 1,
                    actual_input_tokens: Some(1),
                    actual_cached_input_tokens: Some(0),
                    actual_output_tokens: Some(1),
                    actual_tool_units: Some(0),
                    actual_image_units: Some(0),
                    actual_cost_microunits: Some(0),
                    actual_runs: Some(1),
                    idempotency_key: format!("subscription-budget-{}", Uuid::new_v4()),
                    state: "committed".to_owned(),
                    expires_at: (self.clock.now() + Duration::hours(1)).unix_timestamp(),
                    reconciled_at: Some(self.clock.now().unix_timestamp()),
                    settlement_examined_at: 0,
                },
            )
            .await
            .expect("test budget inserts");
            let result =
                result.test_with_budget_reservation(crate::AiBudgetReservationId(budget.id));
            let source_checkpoint_id = Uuid::new_v4();
            let protected_state = json!({
                "protection": "database_managed",
                "value": {"providerTurn": 1}
            });
            let checkpoint_hash = coordinator_checkpoint_hash(
                lease.run_id(),
                lease.attempt_id(),
                lease.lease_generation(),
                source_checkpoint_id,
                "provider_turn_persisted",
                result.provider_kind().as_str(),
                result.provider_model(),
                result.provider_response_id(),
                result.budget_reservation_id().0,
                &protected_state,
            )
            .expect("provider checkpoint hashes");
            let lease = self
                .run_service
                .append_coordinator_checkpoint(
                    lease,
                    crate::PreparedCoordinatorCheckpoint {
                        id: source_checkpoint_id,
                        checkpoint_kind: "provider_turn_persisted".to_owned(),
                        provider_kind: result.provider_kind().as_str().to_owned(),
                        provider_model: result.provider_model().to_owned(),
                        provider_response_id: result.provider_response_id().map(str::to_owned),
                        retained_response_profile: None,
                        budget_reservation_id: result.budget_reservation_id().0,
                        protected_state,
                        checkpoint_hash,
                        completed_tools: Vec::new(),
                        native_binding: None,
                    },
                )
                .await?;
            let resolution = AiAgentRuleResolution::new(rules.clone(), self.clock.now())
                .expect("rule resolution");
            let context = AiSubscriptionWaitRegistrationContext::new(
                self.scope.clone(),
                "subscription-wait-correlation",
                AiToolResultEgressRoute::new(
                    "test-profile",
                    "local-test",
                    crate::AiDestinationTrust::Local,
                    "continue_subscription_wait",
                    "none",
                    "egress-v1",
                )
                .expect("egress route"),
                resolution,
                usage,
                1,
                1,
            )?;
            let context = match delivery {
                Some(delivery) => context.with_capability_delivery(delivery),
                None => context,
            };
            service.register_wait(&lease, &result, context).await
        }

        fn event(&self, sequence: i64, id: &str) -> AiReplayableSubscriptionSourceItem {
            let position = AiSubscriptionReplayPosition::new(
                json!({"sequence": sequence}),
                json!({"head": sequence}),
            )
            .expect("event position");
            AiReplayableSubscriptionSourceItem::Event(
                AiReplayableSubscriptionEvent::new(
                    format!("event-{sequence}"),
                    position,
                    json!({"ParentChanged": {"id": id, "name": format!("Name {sequence}")}}),
                )
                .expect("source event"),
            )
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_registration_replay_and_atomic_adoption_are_bounded() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        assert_eq!(run.state, AiRunState::WaitingSubscription.as_str());
        assert!(run.attempt_id.is_none());
        assert!(run.lease_owner.is_none());
        assert!(run.lease_expires_at.is_none());

        fixture.source.push(fixture.event(1, "other"));
        assert!(matches!(
            fixture
                .service
                .process_next("subscription-worker-a")
                .await
                .expect("nonmatch processes"),
            AiSubscriptionWaitWorkerOutcome::Waiting { waiter_id }
                if waiter_id == registered.waiter_id()
        ));
        let after_nonmatch =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        assert_eq!(after_nonmatch.events_examined, 1);
        assert_eq!(after_nonmatch.state, "waiting");
        assert!(after_nonmatch.claim_owner.is_none());

        fixture.source.push(fixture.event(2, "wanted"));
        assert!(matches!(
            fixture
                .service
                .process_next("subscription-worker-b")
                .await
                .expect("matching event processes"),
            AiSubscriptionWaitWorkerOutcome::Queued { waiter_id, run_id }
                if waiter_id == registered.waiter_id() && run_id == registered.run_id()
        ));
        let adopted =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        assert_eq!(adopted.events_examined, 2);
        assert_eq!(adopted.state, "adopted");
        let queued = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        assert_eq!(queued.state, AiRunState::Queued.as_str());
        assert!(queued.latest_checkpoint_id.is_some());
        let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("adoptions load");
        assert_eq!(adoptions.len(), 1);
        assert_eq!(adoptions[0].state, "queued");
        assert!(matches!(
            fixture
                .service
                .process_next("subscription-worker-c")
                .await
                .expect("adopted wait is not reclaimed"),
            AiSubscriptionWaitWorkerOutcome::Idle
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_retained_registration_parks_confirms_and_persist_loss_cleans_up() {
        let fixture = wait_fixture().await;
        let registered = fixture.register_retained().await;
        assert_eq!(fixture.provider_sessions.parks.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture
                .provider_sessions
                .confirmations
                .load(Ordering::SeqCst),
            1
        );
        assert_eq!(
            fixture
                .provider_sessions
                .cleanup_requests
                .load(Ordering::SeqCst),
            0
        );
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        assert_eq!(run.state, AiRunState::WaitingSubscription.as_str());
        assert!(run.lease_owner.is_none());

        let raced = wait_fixture().await;
        raced
            .provider_sessions
            .invalidate_registration_after_park
            .store(true, Ordering::SeqCst);
        assert!(raced.register_mode(true).await.is_err());
        assert_eq!(raced.provider_sessions.parks.load(Ordering::SeqCst), 1);
        assert_eq!(
            raced.provider_sessions.confirmations.load(Ordering::SeqCst),
            0
        );
        assert_eq!(
            raced
                .provider_sessions
                .cleanup_requests
                .load(Ordering::SeqCst),
            1
        );
    }

    #[cfg(feature = "sqlite")]
    impl WaitFixture {
        fn set_rules(&mut self, configure: impl FnOnce(&mut crate::AiRuleConstraints)) {
            let mut constraints = self.rules.constraints().clone();
            configure(&mut constraints);
            self.rules = crate::AiResolvedRuleSet::new(self.scope.clone(), constraints, Vec::new())
                .expect("test rules");
            Arc::get_mut(&mut self.service)
                .expect("fixture owns the wait service")
                .rule_service = Arc::new(TestRules(self.rules.clone()));
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_allowlisted_subscription_refuses_descriptor_fingerprint() {
        let mut fixture = wait_fixture().await;
        let unrestricted = fixture.register().await;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unrestricted.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        assert_ne!(
            waiter.compiled_descriptor_fingerprint,
            fixture.capability_fingerprint
        );
        fixture.set_rules(|rules| {
            rules.allowed_tool_fingerprints =
                Some(BTreeSet::from([waiter.compiled_descriptor_fingerprint]));
        });

        assert!(matches!(
            fixture.register_mode(false).await,
            Err(AiError::Forbidden)
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_allowlisted_subscription_respects_other_rule_denials() {
        use crate::AiRuleApprovalRequirement::{
            DescriptorPolicy, NeverApplicationTools, OneShotForAllApplicationTools,
        };
        for (enabled, approval) in [
            (false, DescriptorPolicy),
            (true, OneShotForAllApplicationTools),
            (true, NeverApplicationTools),
        ] {
            let mut fixture = wait_fixture().await;
            let fingerprint = fixture.capability_fingerprint.clone();
            fixture.set_rules(|rules| {
                rules.allowed_tool_fingerprints = Some(BTreeSet::from([fingerprint]));
                rules.enabled = enabled;
                rules.approval_requirement = approval;
            });

            let result = fixture.register_mode(false).await;
            if enabled {
                assert!(matches!(result, Err(AiError::Forbidden)));
            } else {
                assert!(matches!(result, Err(AiError::Conflict)));
            }
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_allowlisted_subscription_registers_queues_at_event_limit_and_adopts_once() {
        let mut fixture = wait_fixture().await;
        let fingerprint = fixture.capability_fingerprint.clone();
        fixture.set_rules(|rules| {
            rules.allowed_tool_fingerprints = Some(BTreeSet::from([fingerprint]));
        });
        let registered = fixture
            .register_mode(false)
            .await
            .expect("the capability allowlist admits the direct subscription wait");
        fixture.source.push(fixture.event(1, "other-1"));
        assert!(matches!(
            fixture.service.process_next("limit-worker-a").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Waiting { .. })
        ));
        fixture.source.push(fixture.event(2, "other-2"));
        assert!(matches!(
            fixture.service.process_next("limit-worker-b").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));

        let claimed = fixture
            .run_service
            .claim_next("subscription-resume-worker")
            .await
            .expect("fresh attempt claims")
            .expect("queued adopted run exists");
        let lease = fixture
            .run_service
            .start(&claimed)
            .await
            .expect("fresh attempt starts");
        let checkpoint_id = lease.latest_checkpoint_id().expect("adoption checkpoint");
        let adopted = fixture
            .service
            .adopt_wait(&lease, checkpoint_id)
            .await
            .expect("adoption validates")
            .expect("subscription adoption exists");
        let _ = adopted;
        assert!(matches!(
            fixture.service.adopt_wait(&lease, checkpoint_id).await,
            Err(AiError::Conflict)
        ));
        let consumed = fixture
            .service
            .consume_wait_adoption(&lease, checkpoint_id)
            .await
            .expect("adoption consumes once");
        assert!(consumed.latest_checkpoint_id().is_none());
        assert!(matches!(
            fixture
                .service
                .consume_wait_adoption(&consumed, checkpoint_id)
                .await,
            Err(AiError::Conflict | AiError::NotFound)
        ));
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &checkpoint_id)
                .await
                .expect("adoption loads")
                .expect("adoption exists");
        assert_eq!(waiter.state, "adopted");
        assert_eq!(adoption.state, "consumed");
        assert!(adoption.consumed_at.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_supervised_adapter_adopts_the_same_wait_once() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(matches!(
            fixture.service.process_next("supervised-wait-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        let claimed = fixture
            .run_service
            .claim_next("supervised-resume-worker")
            .await
            .expect("supervised fresh attempt claims")
            .expect("queued wait adoption exists");
        let lease = fixture
            .run_service
            .start(&claimed)
            .await
            .expect("supervised fresh attempt starts");
        let control = AiSupervisedSubscriptionCheckpointControl::new(
            fixture.service.clone(),
            Arc::new(EmptySupervisedCheckpointControl),
        );
        let adopted = crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
            .await
            .expect("classified adoption validates")
            .expect("subscription checkpoint classifies");
        let crate::AiAdoptedClassifiedMutationBatch::Subscription(adopted) = adopted else {
            panic!("wait checkpoint must not be reinterpreted as a mutation checkpoint");
        };
        assert_eq!(
            adopted.checkpoint_id(),
            lease.latest_checkpoint_id().expect("wait checkpoint")
        );
        let consumed = crate::AiAgentSupervisedCheckpointControl::consume_subscription(
            &control, &lease, &adopted,
        )
        .await
        .expect("supervised wait consumes");
        assert!(consumed.latest_checkpoint_id().is_none());
        assert!(matches!(
            crate::AiAgentSupervisedCheckpointControl::consume_subscription(
                &control, &consumed, &adopted,
            )
            .await,
            Err(AiError::Conflict | AiError::NotFound)
        ));
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        assert_eq!(waiter.state, "adopted");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_wait_claims_are_single_worker_fenced() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let (left, right) = tokio::join!(
            fixture.service.claim_next("racing-worker-left"),
            fixture.service.claim_next("racing-worker-right")
        );
        let claims = [left.expect("left claim"), right.expect("right claim")];
        assert_eq!(claims.iter().filter(|claim| claim.is_some()).count(), 1);
        let claim = claims.into_iter().flatten().next().expect("one winner");
        assert_eq!(claim.waiter_id(), registered.waiter_id());
        fixture
            .service
            .release_claim(&claim)
            .await
            .expect("winning fence releases");
        assert!(
            fixture
                .service
                .claim_next("racing-worker-after-release")
                .await
                .expect("later claim")
                .is_some()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_wait_close_refuses_a_closed_epoch() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let claim = fixture
            .service
            .claim_next("closed-epoch-worker")
            .await
            .expect("claim")
            .expect("registered wait should claim");
        // Revoked authority routes the claim to its close transaction.
        fixture.principal_active.store(false, Ordering::SeqCst);
        crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
        assert!(matches!(
            fixture.service.process_claim(claim).await,
            Err(AiError::RuntimeNotReady)
        ));
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        assert_eq!(run.state, AiRunState::WaitingSubscription.as_str());
        assert!(matches!(
            fixture.service.claim_next("closed-epoch-worker-2").await,
            Err(AiError::RuntimeNotReady)
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_reset_and_revocation_close_without_event_disclosure() {
        let reset = wait_fixture().await;
        let reset_wait = reset.register().await;
        reset
            .source
            .push(AiReplayableSubscriptionSourceItem::ResetRequired);
        assert!(matches!(
            reset.service.process_next("reset-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired { waiter_id, .. })
                if waiter_id == reset_wait.waiter_id()
        ));
        let reset_run = AiRunRecord::find_by_id(&reset.database, &reset_wait.run_id().0)
            .await
            .expect("reset run loads")
            .expect("reset run exists");
        assert_eq!(reset_run.state, AiRunState::RecoveryRequired.as_str());

        let revoked = wait_fixture().await;
        let revoked_wait = revoked.register().await;
        revoked.principal_active.store(false, Ordering::SeqCst);
        assert!(matches!(
            revoked.service.process_next("revoked-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
                if waiter_id == revoked_wait.waiter_id()
        ));
        let revoked_run = AiRunRecord::find_by_id(&revoked.database, &revoked_wait.run_id().0)
            .await
            .expect("revoked run loads")
            .expect("revoked run exists");
        assert_eq!(revoked_run.state, AiRunState::Failed.as_str());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_restore_and_retention_treat_recovery_waits_as_closed_tombstones() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let waiting_restore = crate::OrmAiRestoreFactCollector::new(fixture.database.clone())
            .collect("subscription-restore-test")
            .await
            .expect("waiting restore facts collect");
        assert_eq!(
            waiting_restore
                .audit_statuses()
                .get(&crate::AiRestoreAuditKind::CoordinatorCheckpoints),
            Some(&crate::AiRestoreAuditStatus::Invalid { count: 1 })
        );

        fixture
            .source
            .push(AiReplayableSubscriptionSourceItem::ResetRequired);
        assert!(matches!(
            fixture.service.process_next("restore-reset-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired { .. })
        ));
        let recovered_restore = crate::OrmAiRestoreFactCollector::new(fixture.database.clone())
            .collect("subscription-restore-test")
            .await
            .expect("recovery restore facts collect");
        assert_ne!(
            recovered_restore
                .audit_statuses()
                .get(&crate::AiRestoreAuditKind::CoordinatorCheckpoints),
            Some(&crate::AiRestoreAuditStatus::Invalid { count: 1 })
        );
        assert!(
            AiProviderSessionBindingRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .expect("provider bindings load")
                .is_empty(),
            "stateless recovery has an exact provider-session absence proof"
        );

        AiRetentionPolicyRecord::insert(
            &fixture.database,
            CreateAiRetentionPolicyRecordInput {
                scope_key: Some(ai_scope_key(&fixture.scope)),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                tenant_id: fixture.scope.tenant_id.clone(),
                message_retention_seconds: Some(60),
                delta_retention_seconds: 60,
                raw_payload_retention_seconds: 60,
                audit_retention_seconds: 60,
                deleted_content_purge_seconds: 60,
                provider_file_delete_required: true,
                inbox_event_retention_seconds: Some(60),
                inbox_minimum_events: Some(1),
            },
        )
        .await
        .expect("retention policy inserts");
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        AiSessionRecord::update_by_id(
            &fixture.database,
            &run.session_id,
            UpdateAiSessionRecordInput {
                state: Some("deleting".to_owned()),
                deleted_at: Some(Some(TEST_NOW - 120)),
                ..Default::default()
            },
        )
        .await
        .expect("session deletion state updates")
        .expect("session remains");
        let retention = crate::OrmAiSessionRetentionService::new(
            fixture.database.clone(),
            fixture.clock.clone(),
            crate::AiSessionRetentionLimits::default(),
        );
        for _ in 0..16 {
            retention
                .prune_session_content(None)
                .await
                .expect("bounded retention pass succeeds");
            let session = AiSessionRecord::find_by_id(&fixture.database, &run.session_id)
                .await
                .expect("session loads")
                .expect("redacted session shell remains");
            if session.state == "deleted" {
                break;
            }
        }
        let session = AiSessionRecord::find_by_id(&fixture.database, &run.session_id)
            .await
            .expect("session loads")
            .expect("redacted session shell remains");
        assert_eq!(session.state, "deleted");
        assert!(
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0,)
                .await
                .expect("waiter lookup succeeds")
                .is_none()
        );
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .expect("call loads")
            .expect("redacted call metadata remains");
        assert!(call.protected_arguments.is_none());
        assert!(call.protected_result.is_none());
        assert!(call.payload_purged_at.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_stop_closes_waiter_tool_and_run_once() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        let hub = Arc::new(crate::AiRunCancellationHub::new(8).expect("cancellation hub"));
        let cancellation = crate::OrmAiRunCancellationService::new(
            fixture.database.clone(),
            Arc::new(TestAccess(fixture.access_allowed.clone())),
            Arc::new(TestProtection),
            Arc::new(crate::DatabaseManagedContentProtector),
            Arc::new(TestPrincipalResolver {
                principal: fixture.principal.clone(),
                active: fixture.principal_active.clone(),
                clock: fixture.clock.clone(),
            }),
            fixture.clock.clone(),
            crate::AiRunCancellationLimits::default(),
            hub,
        );
        crate::AiRunCancellationService::request_cancellation(
            &cancellation,
            &fixture.principal,
            crate::CancelAiRunInput {
                session_id: run.session_id,
                run_id: run.id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("owner stops wait");
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .expect("call loads")
            .expect("call exists");
        let cancelled = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        assert_eq!(waiter.state, "cancelled");
        assert_eq!(call.state, "cancelled");
        assert_eq!(cancelled.state, AiRunState::Cancelled.as_str());
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(matches!(
            fixture.service.process_next("stopped-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Idle)
        ));
    }

    #[cfg(feature = "sqlite")]
    mod brokered;
    mod brokered_support;
    #[cfg(feature = "sqlite")]
    pub(crate) use brokered::BrokeredReplayFixture;

    fn condition(operator: &str, value: Value) -> AiGraphqlSubscriptionCondition {
        serde_json::from_value(json!({
            "field": "sequence",
            "operator": operator,
            "value": value,
        }))
        .expect("condition should deserialize")
    }

    #[test]
    fn ordered_conditions_preserve_integers_above_f64_precision() {
        let data = json!({"Event": {"sequence": 9_007_199_254_740_993_u64}});
        assert!(
            condition_matches(
                "Event",
                Some(&condition("greater_than", json!(9_007_199_254_740_992_u64),)),
                &data,
            )
            .expect("exact integer comparison should succeed")
        );
        assert!(
            !condition_matches(
                "Event",
                Some(&condition("equal", json!(9_007_199_254_740_992_u64))),
                &data,
            )
            .expect("exact equality should succeed")
        );
    }

    #[test]
    fn malformed_source_state_is_quarantined_not_retried() {
        for error in [
            crate::AiSubscriptionSourceError::InvalidPosition,
            crate::AiSubscriptionSourceError::InvalidEvent,
            crate::AiSubscriptionSourceError::LimitExceeded,
        ] {
            assert!(source_state_is_invalid(&error));
        }
        assert!(!source_state_is_invalid(
            &crate::AiSubscriptionSourceError::Unavailable
        ));
    }

    #[test]
    fn condition_rejects_unknown_or_non_scalar_shape() {
        let missing = json!({"Event": {"other": 1}});
        assert!(matches!(
            condition_matches("Event", Some(&condition("equal", json!(1))), &missing,),
            Err(AiError::ToolExecutionFailed)
        ));
        let composite = json!({"Event": {"sequence": {"nested": 1}}});
        assert!(matches!(
            condition_matches(
                "Event",
                Some(&condition("greater_than", json!(1))),
                &composite,
            ),
            Err(AiError::ToolExecutionFailed)
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn quarantining_invalid_subscription_wait_unsettles_pending_turn_end_triage() {
        use crate::{
            AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionId,
            AiSessionSettledOverride, AiSessionTriageService, OrmAiSessionTriageService,
            SettleAiSessionInput,
        };

        struct AllowTriage;

        #[async_trait]
        impl AiAccessPolicy for AllowTriage {
            async fn can_access_scope(
                &self,
                _: &AuthPrincipal,
                _: &AiScope,
                _: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-quarantine-triage-test", "v1")
            }

            async fn can_access_session(
                &self,
                _: &AuthPrincipal,
                _: AiSessionId,
                _: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-quarantine-triage-test", "v1")
            }
        }

        let fixture = wait_fixture().await;
        let parked = fixture
            .register_mode(false)
            .await
            .expect("subscription wait should park");
        let run = AiRunRecord::find_by_id(&fixture.database, &parked.run_id().0)
            .await
            .expect("run lookup")
            .expect("parked run should exist");
        let session_id = run.session_id;
        let triage = OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriage),
            fixture.clock.clone(),
        );
        let pending = triage
            .settle_session(&fixture.principal, SettleAiSessionInput { session_id })
            .await
            .expect("waiting_subscription session should record PendingTurnEnd");
        assert_eq!(
            pending.settled_override,
            Some(AiSessionSettledOverride::PendingTurnEnd)
        );

        // Break the parked waiter graph so claim_next quarantines both the waiter
        // and the WaitingSubscription run into RecoveryRequired.
        fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            latest_checkpoint_id: Some(None),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("test corruption should commit");

        let claimed = fixture
            .service
            .claim_next("quarantine-wait-triage-worker")
            .await
            .expect("claim_next should quarantine invalid waiter graph cleanly");
        assert!(claimed.is_none());

        let quarantined = AiRunRecord::find_by_id(&fixture.database, &parked.run_id().0)
            .await
            .expect("run lookup")
            .expect("run should exist");
        assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            quarantined.error_code.as_deref(),
            Some("subscription_wait_graph_invalid")
        );

        let after = triage
            .session_triage(&fixture.principal, AiSessionId(session_id))
            .await
            .expect("triage read should succeed")
            .expect("session should be visible");
        assert!(!after.settled);
        assert_eq!(after.settled_at, None);
        assert_eq!(
            after.settled_override,
            Some(AiSessionSettledOverride::Unsettled)
        );
        assert!(after.unsettled_at.is_some());

        let events = AiInboxEventRecord::query(fixture.database.pool())
            .filter(AiInboxEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(20)
            .fetch_all()
            .await
            .expect("inbox events should load");
        assert!(events.iter().any(|event| {
            event.event_type == crate::orm_session_triage::SESSION_TRIAGE_CHANGED_EVENT
                && event.protected_payload.as_ref().is_some_and(|payload| {
                    payload["value"]["action"] == "unsettled"
                        && payload["value"]["reason"] == "run_recovery_required"
                })
        }));
    }

    async fn break_waiter_run_graph(database: &Database<AiOrmBackend>, run_id: Uuid) {
        let run = AiRunRecord::find_by_id(database, &run_id)
            .await
            .expect("run lookup")
            .expect("parked run should exist");
        database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            latest_checkpoint_id: Some(None),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("test run-graph break should commit");
    }

    async fn set_owner_inbox_stream_head(
        database: &Database<AiOrmBackend>,
        principal: &AuthPrincipal,
        stream_head: i64,
    ) {
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let streams = database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiInboxStreamRecord>()
                        .filter(AiInboxStreamRecordWhereInput {
                            principal_kind: Some(StringFilter {
                                eq: Some(principal_kind),
                                ..Default::default()
                            }),
                            principal_subject: Some(StringFilter {
                                eq: Some(principal_subject),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(4)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("inbox stream lookup should succeed");
        let stream = streams
            .into_iter()
            .next()
            .expect("owner inbox stream should exist after triage settle");
        database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let updated = tx
                        .compare_and_swap::<AiInboxStreamRecord>(
                            &stream.id,
                            stream.row_version,
                            AiInboxStreamRecordWhereInput::default(),
                            UpdateAiInboxStreamRecordInput {
                                stream_head: Some(stream_head),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("inbox stream update should commit");
    }

    async fn load_waiter_audit_events(
        database: &Database<AiOrmBackend>,
        action: &str,
    ) -> Vec<AiAuditEventRecord> {
        let action = action.to_owned();
        database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiAuditEventRecord>()
                        .filter(AiAuditEventRecordWhereInput {
                            action: Some(StringFilter {
                                eq: Some(action),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(50)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("audit events should query")
    }

    #[tokio::test]
    #[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
    async fn database_parity_unquarantinable_subscription_wait_does_not_block_other_claims() {
        use crate::{
            AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionId,
            AiSessionSettledOverride, AiSessionTriageService, OrmAiSessionTriageService,
            SettleAiSessionInput,
        };

        struct AllowTriage;

        #[async_trait]
        impl AiAccessPolicy for AllowTriage {
            async fn can_access_scope(
                &self,
                _: &AuthPrincipal,
                _: &AiScope,
                _: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-quarantine-isolation-test", "v1")
            }

            async fn can_access_session(
                &self,
                _: &AuthPrincipal,
                _: AiSessionId,
                _: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-quarantine-isolation-test", "v1")
            }
        }

        let fixture = wait_fixture().await;
        for _ in 0..4 {
            let _ = fixture.register().await;
        }

        // Load waiters and sort in the exact claim-candidate order so the first
        // two are guaranteed to be visited before the healthy waiters on every
        // backend (SQL Server orders UNIQUEIDENTIFIER bytes differently from
        // RFC-4122 Uuid::cmp).
        let mut ordered = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiSubscriptionWaiterRecord>()
                        .default_order()
                        .internal_limit(10)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("registered waiters should load");
        ordered.sort_by_key(|waiter| (waiter.updated_at, waiter.id));
        assert_eq!(ordered.len(), 4);
        let quarantinable = ordered[0].clone();
        let unquarantinable = ordered[1].clone();
        let healthy_first = ordered[2].clone();
        let healthy_second = ordered[3].clone();

        // Record PendingTurnEnd triage only on the second waiter's owning
        // session so its quarantine runs the triage inbox hook, while the first
        // waiter's quarantine succeeds independently.
        let triage = OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriage),
            fixture.clock.clone(),
        );
        let pending = triage
            .settle_session(
                &fixture.principal,
                SettleAiSessionInput {
                    session_id: unquarantinable.session_id,
                },
            )
            .await
            .expect("waiting_subscription session should record PendingTurnEnd");
        assert_eq!(
            pending.settled_override,
            Some(AiSessionSettledOverride::PendingTurnEnd)
        );

        break_waiter_run_graph(&fixture.database, quarantinable.run_id).await;
        break_waiter_run_graph(&fixture.database, unquarantinable.run_id).await;
        // Corrupt the owner's inbox stream so on_run_terminal(..., RecoveryRequired, ..)
        // fails while quarantining `unquarantinable`.
        set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

        // Pass 1: quarantinable commits, unquarantinable rolls back and rotates,
        // and the first healthy waiter is still claimed.
        let claim_one = fixture
            .service
            .claim_next("isolation-worker-1")
            .await
            .expect("unquarantinable waiter must not block claiming other waiters")
            .expect("first healthy waiter should be claimed");
        assert_eq!(claim_one.waiter_id().0, healthy_first.id);
        assert_eq!(claim_one.run_id().0, healthy_first.run_id);

        // First invalid waiter stayed quarantined (not rolled back by the second).
        let quarantined_waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &quarantinable.id)
                .await
                .expect("waiter lookup")
                .expect("quarantinable waiter exists");
        assert_eq!(quarantined_waiter.state, "recovery_required");
        let quarantined_run = AiRunRecord::find_by_id(&fixture.database, &quarantinable.run_id)
            .await
            .expect("run lookup")
            .expect("quarantinable run exists");
        assert_eq!(quarantined_run.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            quarantined_run.error_code.as_deref(),
            Some("subscription_wait_graph_invalid")
        );

        // Unquarantinable waiter rolled back atomically and rotated behind fresh rows.
        let bad_waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unquarantinable.id)
                .await
                .expect("bad waiter lookup")
                .expect("bad waiter exists");
        assert_eq!(bad_waiter.state, "waiting");
        assert_eq!(bad_waiter.claim_owner, None);
        let first_rotation_stamp = bad_waiter
            .claim_expires_at
            .expect("failed waiter should be rotated with a progress stamp");
        assert_eq!(first_rotation_stamp, TEST_NOW);
        let first_rotation_version = bad_waiter.row_version;
        let bad_run = AiRunRecord::find_by_id(&fixture.database, &unquarantinable.run_id)
            .await
            .expect("bad run lookup")
            .expect("bad run exists");
        assert_eq!(bad_run.state, AiRunState::WaitingSubscription.as_str());
        assert_eq!(
            bad_run.error_code.as_deref(),
            Some("subscription_wait_registered")
        );
        let still_pending = triage
            .session_triage(&fixture.principal, AiSessionId(unquarantinable.session_id))
            .await
            .expect("triage read")
            .expect("session visible");
        assert_eq!(
            still_pending.settled_override,
            Some(AiSessionSettledOverride::PendingTurnEnd)
        );

        // Failure is recorded durably without leaking sensitive principal/session data.
        let failures = load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed",
        )
        .await;
        assert_eq!(failures.len(), 1);
        let failure = &failures[0];
        assert_eq!(failure.actor_principal_kind, "ai_worker");
        assert_eq!(failure.actor_subject, "isolation-worker-1");
        assert_eq!(failure.resource_kind, "ai_subscription_waiter");
        assert_eq!(failure.resource_reference, unquarantinable.id.to_string());
        assert_eq!(failure.outcome, "failed");
        assert_eq!(failure.reason_code, "subscription_wait_quarantine_failed");
        assert_eq!(failure.correlation_id, unquarantinable.run_id.to_string());
        assert_eq!(
            failure.causation_id.as_deref(),
            Some(unquarantinable.id.to_string()).as_deref()
        );
        let serialized_failure = serde_json::to_string(failure).expect("audit serializes");
        assert!(!serialized_failure.contains(fixture.principal.subject()));
        assert!(!serialized_failure.contains("Subscription wait test"));

        // Pass 2: even with a 1-row scan window and no clock advance, the
        // rotated bad waiter does not block claiming the second healthy waiter.
        let single_scan = fixture.service_with_limits(
            AiSubscriptionWaitLimits::new(
                Duration::minutes(2),
                Duration::minutes(5),
                1,
                4,
                512 * 1024,
                512 * 1024,
            )
            .expect("single-scan limits"),
        );
        let claim_two = single_scan
            .claim_next("isolation-worker-2")
            .await
            .expect("rotated bad waiter must not block subsequent single-scan claim")
            .expect("second healthy waiter should be claimed");
        assert_eq!(claim_two.waiter_id().0, healthy_second.id);
        assert_ne!(claim_two.waiter_id(), claim_one.waiter_id());
        assert_eq!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_quarantine_failed"
            )
            .await
            .len(),
            1,
            "fresh healthy waiter should be claimed ahead of the rotated bad waiter"
        );

        // Pass 3: with only the unquarantinable waiter remaining, claim_next
        // surfaces the persistence failure and advances rotation without
        // appending another durable audit row for the same failure episode.
        assert!(matches!(
            fixture.service.claim_next("isolation-worker-3").await,
            Err(AiError::PersistenceFailed)
        ));
        let failures_after_retry = load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed",
        )
        .await;
        assert_eq!(
            failures_after_retry.len(),
            1,
            "repeat failures in the same episode must not append unbounded durable audit rows"
        );
        let rotated_again =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unquarantinable.id)
                .await
                .expect("bad waiter lookup")
                .expect("bad waiter exists");
        assert!(
            rotated_again.row_version > first_rotation_version,
            "repeated failure in the same second should still advance rotation version"
        );
        assert_eq!(
            rotated_again.claim_expires_at,
            Some(first_rotation_stamp),
            "rotation stamp must stay pinned to current time instead of drifting ahead"
        );

        // Pass 4: repairing the inbox stream lets a subsequent claim pass
        // quarantine the previously blocked waiter atomically.
        set_owner_inbox_stream_head(&fixture.database, &fixture.principal, 1).await;
        assert_eq!(
            fixture
                .service
                .claim_next("isolation-worker-4")
                .await
                .expect("repaired waiter should quarantine cleanly"),
            None
        );
        let repaired_waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unquarantinable.id)
                .await
                .expect("repaired waiter lookup")
                .expect("repaired waiter exists");
        assert_eq!(repaired_waiter.state, "recovery_required");
        assert_eq!(repaired_waiter.claim_owner, None);
        assert_eq!(repaired_waiter.claim_expires_at, None);
        let repaired_run = AiRunRecord::find_by_id(&fixture.database, &unquarantinable.run_id)
            .await
            .expect("repaired run lookup")
            .expect("repaired run exists");
        assert_eq!(repaired_run.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            repaired_run.error_code.as_deref(),
            Some("subscription_wait_graph_invalid")
        );
        let after_repair = triage
            .session_triage(&fixture.principal, AiSessionId(unquarantinable.session_id))
            .await
            .expect("triage read")
            .expect("session visible");
        assert!(!after_repair.settled);
        assert_eq!(
            after_repair.settled_override,
            Some(AiSessionSettledOverride::Unsettled)
        );
        let quarantined_audits =
            load_waiter_audit_events(&fixture.database, "ai.subscription_wait.claim_quarantined")
                .await;
        assert!(
            quarantined_audits
                .iter()
                .any(|event| event.resource_reference == unquarantinable.id.to_string()),
            "quarantined waiter should have a durable quarantine audit event"
        );
        assert_eq!(
            fixture
                .service
                .claim_next("isolation-worker-5")
                .await
                .expect("idle claim after quarantine"),
            None
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_single_scan_window_rotates_unquarantinable_waiter_before_claiming_next() {
        use crate::{
            AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionId,
            AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
        };

        struct AllowTriage;

        #[async_trait]
        impl AiAccessPolicy for AllowTriage {
            async fn can_access_scope(
                &self,
                _: &AuthPrincipal,
                _: &AiScope,
                _: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-single-scan-test", "v1")
            }

            async fn can_access_session(
                &self,
                _: &AuthPrincipal,
                _: AiSessionId,
                _: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-single-scan-test", "v1")
            }
        }

        let limits = AiSubscriptionWaitLimits::new(
            Duration::minutes(2),
            Duration::minutes(5),
            1,
            4,
            512 * 1024,
            512 * 1024,
        )
        .expect("single-scan limits");
        let fixture = wait_fixture_with_limits(limits).await;
        let _ = fixture.register().await;
        let _ = fixture.register().await;

        let ordered = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiSubscriptionWaiterRecord>()
                        .default_order()
                        .internal_limit(4)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("registered waiters should load");
        let bad = ordered[0].clone();
        let good = ordered[1].clone();

        let triage = OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriage),
            fixture.clock.clone(),
        );
        triage
            .settle_session(
                &fixture.principal,
                SettleAiSessionInput {
                    session_id: bad.session_id,
                },
            )
            .await
            .expect("triage settle succeeds");
        break_waiter_run_graph(&fixture.database, bad.run_id).await;
        set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

        // First single-row pass hits only the bad waiter, fails, records and rotates it.
        assert!(matches!(
            fixture.service.claim_next("single-scan-worker-1").await,
            Err(AiError::PersistenceFailed)
        ));
        // Second single-row pass immediately claims the healthy waiter without
        // waiting for the clock to advance.
        let claim = fixture
            .service
            .claim_next("single-scan-worker-2")
            .await
            .expect("second pass should claim healthy waiter")
            .expect("healthy waiter should be claimed");
        assert_eq!(claim.waiter_id().0, good.id);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_rotated_healthy_waiter_is_not_starved_and_processes_timeout() {
        struct RefuseWaitAdoptionReads {
            refuse: Arc<AtomicBool>,
        }

        impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseWaitAdoptionReads {
            fn can_access_entity<'a>(
                &'a self,
                _context: Option<&'a async_graphql::Context<'_>>,
                _database: &'a Database<AiOrmBackend>,
                entity_name: &'static str,
                _policy_key: Option<&'static str>,
                kind: graphql_orm::graphql::orm::EntityAccessKind,
                surface: graphql_orm::graphql::orm::EntityAccessSurface,
            ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>>
            {
                let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
                    && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
                    && self.refuse.load(Ordering::SeqCst);
                let allowed = surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository
                    && !refused;
                Box::pin(async move { Ok(allowed) })
            }
        }

        const SCAN_WINDOW: usize = 4;
        let limits = AiSubscriptionWaitLimits::new(
            Duration::minutes(2),
            Duration::minutes(5),
            SCAN_WINDOW,
            4,
            512 * 1024,
            512 * 1024,
        )
        .expect("bounded scan limits");
        let fixture = wait_fixture_with_limits(limits).await;

        // Register one waiter at TEST_NOW (timeout = TEST_NOW + 60) and trigger
        // a genuine non-quarantine operational failure so it rotates with
        // `ai.subscription_wait.claim_candidate_failed`.
        let rotated_retry_wait = fixture.register().await;
        let refuse = Arc::new(AtomicBool::new(true));
        let mut guarded_db = fixture.database.clone();
        guarded_db.set_entity_policy(RefuseWaitAdoptionReads {
            refuse: refuse.clone(),
        });
        let guarded_runs = OrmAiRunService::new(
            guarded_db,
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
                .expect("run limits"),
        );
        let guarded_service = OrmAiSubscriptionWaitService::new(
            guarded_runs,
            fixture.runtime.clone(),
            fixture.sources.clone(),
            Arc::new(TestRules(fixture.rules.clone())),
            Arc::new(TestEgressAudit),
            fixture.clock.clone(),
            limits,
        )
        .with_provider_session_service(fixture.provider_sessions.clone());

        // First failing pass rotates the waiter and writes one durable
        // `claim_candidate_failed` audit event.
        assert!(matches!(
            guarded_service.claim_next("transient-fail-worker-1").await,
            Err(AiError::Forbidden)
        ));
        let claim_failures = load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_candidate_failed",
        )
        .await;
        assert_eq!(claim_failures.len(), 1);
        assert_eq!(
            claim_failures[0].resource_reference,
            rotated_retry_wait.waiter_id().0.to_string()
        );
        assert_eq!(claim_failures[0].outcome, "failed");
        assert_eq!(
            claim_failures[0].reason_code,
            "subscription_wait_claim_failed"
        );
        assert_eq!(claim_failures[0].resource_kind, "ai_subscription_waiter");
        assert!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_quarantine_failed"
            )
            .await
            .is_empty(),
            "operational read refusal must not quarantine or log as quarantine failure"
        );

        // A second failing pass while the refusal persists must not grow the
        // durable audit log, even as rotation versions advance.
        assert!(matches!(
            guarded_service.claim_next("transient-fail-worker-2").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_candidate_failed"
            )
            .await
            .len(),
            1,
            "repeat claim_candidate_failed passes must not append unbounded audit rows"
        );
        let rotated_record = AiSubscriptionWaiterRecord::find_by_id(
            &fixture.database,
            &rotated_retry_wait.waiter_id().0,
        )
        .await
        .expect("rotated waiter lookup")
        .expect("rotated waiter exists");
        assert_eq!(rotated_record.state, "waiting");
        assert_eq!(rotated_record.claim_expires_at, Some(TEST_NOW));
        assert_eq!(rotated_record.row_version, 2);

        // Transient refusal recovers. Advance the clock slightly and add more
        // than one full scan window (`SCAN_WINDOW + 2 = 6`) of healthy waiters
        // with later timeouts (`TEST_NOW + 70`).
        refuse.store(false, Ordering::SeqCst);
        fixture.clock.advance_seconds(10);
        for _ in 0..(SCAN_WINDOW + 2) {
            let _ = fixture.register().await;
        }

        // Keep cycling healthy waiters via `process_next` (stream ends with no
        // event, so each healthy waiter releases back to `waiting` with
        // `claim_expires_at = None`). Even with >1 scan window of healthy
        // waiters, the rotated waiter is retried within bounded passes.
        let mut retried = false;
        for pass in 0..(SCAN_WINDOW * 4) {
            let outcome = fixture
                .service
                .process_next(format!("fair-worker-{pass}"))
                .await
                .expect("healthy pass should succeed");
            if outcome
                == (AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: rotated_retry_wait.waiter_id(),
                })
            {
                retried = true;
                break;
            }
        }
        assert!(
            retried,
            "rotated waiter must be retried within bounded passes behind >1 scan window of healthy waiters"
        );

        // Now verify a rotated waiter whose `expires_at` elapses cannot have
        // its timeout starved behind >1 scan window of non-expired healthy
        // waiters. Rotate `rotated_retry_wait` directly via CAS with a
        // pre-expiry rotation stamp and high row_version (simulating repeated
        // transient failures before expiry), then advance past `TEST_NOW + 60`
        // while the 6 healthy waiters still expire at `TEST_NOW + 70`.
        let before_timeout = AiSubscriptionWaiterRecord::find_by_id(
            &fixture.database,
            &rotated_retry_wait.waiter_id().0,
        )
        .await
        .expect("waiter lookup")
        .expect("waiter exists");
        fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let updated = tx
                        .compare_and_swap::<AiSubscriptionWaiterRecord>(
                            &before_timeout.id,
                            before_timeout.row_version,
                            waiter_exact_state("waiting"),
                            UpdateAiSubscriptionWaiterRecordInput {
                                state: Some("waiting".to_owned()),
                                claim_owner: Some(None),
                                claim_expires_at: Some(Some(TEST_NOW + 10)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .expect("pre-timeout rotated state should commit");
        let confirmed_rotated = AiSubscriptionWaiterRecord::find_by_id(
            &fixture.database,
            &rotated_retry_wait.waiter_id().0,
        )
        .await
        .expect("waiter lookup")
        .expect("waiter exists");
        assert_eq!(confirmed_rotated.state, "waiting");
        assert_eq!(confirmed_rotated.claim_expires_at, Some(TEST_NOW + 10));

        // Advance clock to TEST_NOW + 61 (past rotated_retry_wait's expiry of
        // TEST_NOW + 60, while the 6 healthy waiters remain active until TEST_NOW + 70).
        fixture.clock.advance_seconds(51);
        let outcome = fixture
            .service
            .process_next("timeout-worker-1")
            .await
            .expect("overdue rotated waiter timeout pass should succeed");
        assert_eq!(
            outcome,
            AiSubscriptionWaitWorkerOutcome::Queued {
                waiter_id: rotated_retry_wait.waiter_id(),
                run_id: rotated_retry_wait.run_id(),
            },
            "timed-out rotated waiter must be claimed and queued for timeout without starvation"
        );
    }

    #[tokio::test]
    #[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
    async fn database_parity_concurrent_wait_claim_race_awards_one_winner_without_rotating() {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;

        for round in 0..3 {
            let left_worker = format!("parity-race-left-{round}");
            let right_worker = format!("parity-race-right-{round}");
            let (left, right) = tokio::join!(
                fixture.service.claim_next(left_worker),
                fixture.service.claim_next(right_worker),
            );
            let claims = [
                left.expect("left racer should succeed without spurious failure"),
                right.expect("right racer should succeed without spurious failure"),
            ];
            assert_eq!(
                claims.iter().filter(|claim| claim.is_some()).count(),
                1,
                "round {round}: exactly one racing worker must win the claim"
            );
            let winner = claims
                .into_iter()
                .flatten()
                .next()
                .expect("one winning claim");
            assert_eq!(winner.waiter_id(), registered.waiter_id());
            assert_eq!(winner.run_id(), registered.run_id());

            // Losing a race must never record a failure audit event or rotate a
            // healthy waiter.
            assert!(
                load_waiter_audit_events(
                    &fixture.database,
                    "ai.subscription_wait.claim_candidate_failed"
                )
                .await
                .is_empty(),
                "round {round}: losing a claim race must not emit claim_candidate_failed"
            );
            assert!(
                load_waiter_audit_events(
                    &fixture.database,
                    "ai.subscription_wait.claim_quarantine_failed"
                )
                .await
                .is_empty(),
                "round {round}: losing a claim race must not emit claim_quarantine_failed"
            );

            fixture
                .service
                .release_claim(&winner)
                .await
                .expect("winning worker should release cleanly");
            let released = AiSubscriptionWaiterRecord::find_by_id(
                &fixture.database,
                &registered.waiter_id().0,
            )
            .await
            .expect("released waiter lookup")
            .expect("waiter should exist");
            assert_eq!(released.state, "waiting");
            assert_eq!(released.claim_owner, None);
            assert_eq!(released.claim_expires_at, None);
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn claim_next_rotates_more_than_eight_failing_waiters_in_one_pass() {
        use crate::{
            AiAccessDecision, AiAccessPolicy, AiSessionId, AiSessionSettledOverride,
            AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
        };

        struct AllowTriage;

        #[async_trait]
        impl AiAccessPolicy for AllowTriage {
            async fn can_access_scope(
                &self,
                _principal: &AuthPrincipal,
                _scope: &AiScope,
                _action: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-bulk-rotation-test", "v1")
            }

            async fn can_access_session(
                &self,
                _principal: &AuthPrincipal,
                _session_id: AiSessionId,
                _action: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-bulk-rotation-test", "v1")
            }
        }

        const FAILING_COUNT: usize = 12;
        const SCAN_WINDOW: usize = 16;
        let limits = AiSubscriptionWaitLimits::new(
            Duration::minutes(2),
            Duration::minutes(5),
            SCAN_WINDOW,
            4,
            512 * 1024,
            512 * 1024,
        )
        .expect("bounded scan limits");
        let fixture = wait_fixture_with_limits(limits).await;

        let mut registered = Vec::with_capacity(FAILING_COUNT + 1);
        for _ in 0..=FAILING_COUNT {
            registered.push(fixture.register().await);
        }

        let mut ordered = Vec::with_capacity(registered.len());
        for wait in &registered {
            let row =
                AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &wait.waiter_id().0)
                    .await
                    .expect("waiter lookup")
                    .expect("waiter exists");
            ordered.push(row);
        }
        ordered.sort_by_key(|row| (row.updated_at, row.id));

        let triage = OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriage),
            fixture.clock.clone(),
        );
        for broken in &ordered[..FAILING_COUNT] {
            let pending = triage
                .settle_session(
                    &fixture.principal,
                    SettleAiSessionInput {
                        session_id: broken.session_id,
                    },
                )
                .await
                .expect("waiting_subscription session should record PendingTurnEnd");
            assert_eq!(
                pending.settled_override,
                Some(AiSessionSettledOverride::PendingTurnEnd)
            );
            break_waiter_run_graph(&fixture.database, broken.run_id).await;
        }
        set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

        let healthy = &ordered[FAILING_COUNT];
        let claim = fixture
            .service
            .claim_next("bulk-rotation-worker")
            .await
            .expect("single pass must skip >8 failing waiters and reach healthy waiter")
            .expect("healthy waiter should be claimed in the same pass");
        assert_eq!(claim.waiter_id().0, healthy.id);

        // Every one of the 12 failing waiters must have been rotated on this single
        // pass (no artificial 8-per-pass cap leaving waiters 9..12 unrotated).
        for (idx, broken) in ordered[..FAILING_COUNT].iter().enumerate() {
            let reloaded = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &broken.id)
                .await
                .expect("broken waiter lookup")
                .expect("broken waiter exists");
            assert_eq!(reloaded.state, "waiting");
            assert_eq!(
                reloaded.claim_expires_at,
                Some(TEST_NOW),
                "failing waiter #{idx} beyond the old 8-per-pass cap must be rotated in pass 1"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn claim_next_repeat_failure_warning_is_true_rate_limit() {
        use std::sync::atomic::{AtomicBool, Ordering};

        const CLAIM_ACTION: &str = "ai.subscription_wait.claim_candidate_failed";
        const QUARANTINE_ACTION: &str = "ai.subscription_wait.claim_quarantine_failed";

        struct RefuseWaitAdoptionReads {
            refuse: Arc<AtomicBool>,
        }

        impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseWaitAdoptionReads {
            fn can_access_entity<'a>(
                &'a self,
                _context: Option<&'a async_graphql::Context<'_>>,
                _database: &'a Database<AiOrmBackend>,
                entity_name: &'static str,
                _policy_key: Option<&'static str>,
                kind: graphql_orm::graphql::orm::EntityAccessKind,
                surface: graphql_orm::graphql::orm::EntityAccessSurface,
            ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>>
            {
                let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
                    && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
                    && self.refuse.load(Ordering::SeqCst);
                let allowed = surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository
                    && !refused;
                Box::pin(async move { Ok(allowed) })
            }
        }

        let limits = AiSubscriptionWaitLimits::new(
            Duration::minutes(2),
            Duration::minutes(5),
            8,
            4,
            512 * 1024,
            512 * 1024,
        )
        .expect("limits");
        let fixture = wait_fixture_with_limits(limits).await;
        let wait = fixture.register().await;
        let waiter_id = wait.waiter_id().0;

        let refuse = Arc::new(AtomicBool::new(true));
        let mut guarded_db = fixture.database.clone();
        guarded_db.set_entity_policy(RefuseWaitAdoptionReads {
            refuse: refuse.clone(),
        });
        let make_guarded_service = || {
            let guarded_runs = OrmAiRunService::new(
                guarded_db.clone(),
                fixture.clock.clone(),
                crate::AiRunServiceLimits::new(
                    Duration::minutes(5),
                    Duration::minutes(5),
                    16,
                    3,
                    8,
                )
                .expect("run limits"),
            );
            OrmAiSubscriptionWaitService::new(
                guarded_runs,
                fixture.runtime.clone(),
                fixture.sources.clone(),
                Arc::new(TestRules(fixture.rules.clone())),
                Arc::new(TestEgressAudit),
                fixture.clock.clone(),
                limits,
            )
            .with_provider_session_service(fixture.provider_sessions.clone())
        };

        // 1. Direct deterministic unit test of the rate-limit decision logic
        //    (avoiding global tracing-core callsite interest races across parallel tests).
        let unit_service = make_guarded_service();
        let synthetic_waiter = Uuid::new_v4();
        unit_service.record_failure_warning(synthetic_waiter, 1_000, CLAIM_ACTION);
        for offset in [10, 20, 30, 40, 50] {
            assert!(
                !unit_service.should_warn_repeat_failure(
                    synthetic_waiter,
                    1_000 + offset,
                    Some(1_000 + offset - 10),
                    CLAIM_ACTION,
                ),
                "t=+{offset}s must remain suppressed within the 60s window"
            );
        }
        assert!(
            unit_service.should_warn_repeat_failure(
                synthetic_waiter,
                1_060,
                Some(1_050),
                CLAIM_ACTION,
            ),
            "true 60s rate limit must warn again at t=+60s despite 10s retry cadence"
        );
        assert!(
            !unit_service.should_warn_repeat_failure(
                synthetic_waiter,
                1_070,
                Some(1_060),
                CLAIM_ACTION,
            ),
            "t=+70s must remain suppressed after the t=+60s warning"
        );
        assert!(
            unit_service.should_warn_repeat_failure(
                synthetic_waiter,
                1_120,
                Some(1_070),
                CLAIM_ACTION,
            ),
            "true 60s rate limit must warn again at t=+120s"
        );

        // Restart seeding from a persisted rotation stamp: within 60s stays quiet
        // and anchors at the persisted stamp so the next warning fires at +60s.
        let restarted_waiter = Uuid::new_v4();
        assert!(
            !unit_service.should_warn_repeat_failure(
                restarted_waiter,
                2_010,
                Some(2_000),
                CLAIM_ACTION,
            ),
            "restart 10s after persisted rotation stamp must not burst a warning"
        );
        assert!(
            !unit_service.should_warn_repeat_failure(
                restarted_waiter,
                2_050,
                Some(2_010),
                CLAIM_ACTION,
            ),
            "restart anchor must stay at persisted stamp 2_000 through t=2_050"
        );
        assert!(
            unit_service.should_warn_repeat_failure(
                restarted_waiter,
                2_060,
                Some(2_050),
                CLAIM_ACTION,
            ),
            "restart anchor 2_000 must allow warning at t=2_060"
        );

        // Restart when persisted rotation stamp is already >= 60s old warns immediately.
        let stale_restart_waiter = Uuid::new_v4();
        assert!(unit_service.should_warn_repeat_failure(
            stale_restart_waiter,
            3_060,
            Some(3_000),
            CLAIM_ACTION,
        ));
        assert!(!unit_service.should_warn_repeat_failure(
            stale_restart_waiter,
            3_070,
            Some(3_060),
            CLAIM_ACTION,
        ));

        // Failure-kind change tracking: audits each distinct kind at most once per episode
        // (preventing unbounded audit growth under A/B/A/B oscillation).
        assert!(!unit_service.failure_kind_changed(synthetic_waiter, CLAIM_ACTION));
        assert!(unit_service.failure_kind_changed(synthetic_waiter, QUARANTINE_ACTION));
        unit_service.record_failure_warning(synthetic_waiter, 1_125, QUARANTINE_ACTION);
        assert!(!unit_service.failure_kind_changed(synthetic_waiter, QUARANTINE_ACTION));
        assert!(
            !unit_service.failure_kind_changed(synthetic_waiter, CLAIM_ACTION),
            "oscillating back to an already-audited failure kind in the same episode must not re-audit"
        );
        unit_service.clear_failure_episode(synthetic_waiter);
        assert!(!unit_service.failure_kind_changed(synthetic_waiter, QUARANTINE_ACTION));

        // 2. End-to-end claim_next state-machine check across t=0..180s (including restart).
        let guarded_service = make_guarded_service();
        let last_warned_at = |svc: &OrmAiSubscriptionWaitService| {
            svc.failure_episode_state
                .lock()
                .expect("failure episode mutex")
                .get(&waiter_id)
                .map(|state| state.last_warned_at)
        };

        // t=0: first failure transition records initial warning anchor at TEST_NOW.
        assert!(matches!(
            guarded_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW));

        // t=10, 20, 30, 40, 50: rotation stamp advances on disk, warning anchor stays at TEST_NOW.
        for step in 1..=5_i64 {
            fixture.clock.advance_seconds(10);
            assert!(matches!(
                guarded_service.claim_next("rate-limit-worker").await,
                Err(AiError::Forbidden)
            ));
            assert_eq!(
                last_warned_at(&guarded_service),
                Some(TEST_NOW),
                "step {step} (t={}s) must keep warning anchor at TEST_NOW",
                step * 10
            );
            let persisted = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &waiter_id)
                .await
                .expect("waiter lookup")
                .expect("waiter exists");
            assert_eq!(persisted.claim_expires_at, Some(TEST_NOW + step * 10));
        }

        // t=60: 60s elapsed since TEST_NOW -> warning anchor advances to TEST_NOW + 60.
        fixture.clock.advance_seconds(10);
        assert!(matches!(
            guarded_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW + 60));

        // t=70: suppressed again -> anchor stays at TEST_NOW + 60.
        fixture.clock.advance_seconds(10);
        assert!(matches!(
            guarded_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW + 60));

        // t=120: 60s elapsed since t=60 -> warning anchor advances to TEST_NOW + 120.
        fixture.clock.advance_seconds(50);
        assert!(matches!(
            guarded_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW + 120));

        // Simulated restart at t=130 (10s after persisted rotation stamp TEST_NOW + 120):
        // fresh service seeds from the persisted stamp rather than warning immediately,
        // then warns at t=180.
        let restarted_service = make_guarded_service();
        fixture.clock.advance_seconds(10);
        assert!(matches!(
            restarted_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&restarted_service), Some(TEST_NOW + 120));

        fixture.clock.advance_seconds(40);
        assert!(matches!(
            restarted_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&restarted_service), Some(TEST_NOW + 120));

        fixture.clock.advance_seconds(10);
        assert!(matches!(
            restarted_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(last_warned_at(&restarted_service), Some(TEST_NOW + 180));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn claim_next_audits_failure_kind_change_mid_episode() {
        use crate::{
            AiAccessDecision, AiAccessPolicy, AiSessionId, AiSessionSettledOverride,
            AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
        };
        use std::sync::atomic::{AtomicBool, Ordering};

        struct AllowTriage;

        #[async_trait]
        impl AiAccessPolicy for AllowTriage {
            async fn can_access_scope(
                &self,
                _principal: &AuthPrincipal,
                _scope: &AiScope,
                _action: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-kind-change-test", "v1")
            }

            async fn can_access_session(
                &self,
                _principal: &AuthPrincipal,
                _session_id: AiSessionId,
                _action: AiSessionAction,
            ) -> AiAccessDecision {
                AiAccessDecision::allow("sub-wait-kind-change-test", "v1")
            }
        }

        struct RefuseWaitAdoptionReads {
            refuse: Arc<AtomicBool>,
        }

        impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseWaitAdoptionReads {
            fn can_access_entity<'a>(
                &'a self,
                _context: Option<&'a async_graphql::Context<'_>>,
                _database: &'a Database<AiOrmBackend>,
                entity_name: &'static str,
                _policy_key: Option<&'static str>,
                kind: graphql_orm::graphql::orm::EntityAccessKind,
                surface: graphql_orm::graphql::orm::EntityAccessSurface,
            ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>>
            {
                let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
                    && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
                    && self.refuse.load(Ordering::SeqCst);
                let allowed = surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository
                    && !refused;
                Box::pin(async move { Ok(allowed) })
            }
        }

        let limits = AiSubscriptionWaitLimits::new(
            Duration::minutes(2),
            Duration::minutes(5),
            8,
            4,
            512 * 1024,
            512 * 1024,
        )
        .expect("limits");
        let fixture = wait_fixture_with_limits(limits).await;
        let wait = fixture.register().await;
        let waiter_row =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &wait.waiter_id().0)
                .await
                .expect("waiter lookup")
                .expect("waiter exists");

        // Prepare PendingTurnEnd triage so breaking the run graph + inbox stream
        // later triggers a quarantine failure on this same waiter.
        let triage = OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriage),
            fixture.clock.clone(),
        );
        let pending = triage
            .settle_session(
                &fixture.principal,
                SettleAiSessionInput {
                    session_id: waiter_row.session_id,
                },
            )
            .await
            .expect("PendingTurnEnd triage should record");
        assert_eq!(
            pending.settled_override,
            Some(AiSessionSettledOverride::PendingTurnEnd)
        );

        let refuse = Arc::new(AtomicBool::new(true));
        let mut guarded_db = fixture.database.clone();
        guarded_db.set_entity_policy(RefuseWaitAdoptionReads {
            refuse: refuse.clone(),
        });
        let guarded_runs = OrmAiRunService::new(
            guarded_db,
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
                .expect("run limits"),
        );
        let guarded_service = OrmAiSubscriptionWaitService::new(
            guarded_runs,
            fixture.runtime.clone(),
            fixture.sources.clone(),
            Arc::new(TestRules(fixture.rules.clone())),
            Arc::new(TestEgressAudit),
            fixture.clock.clone(),
            limits,
        )
        .with_provider_session_service(fixture.provider_sessions.clone());

        // Pass 1 & 2: claim_candidate_failed writes exactly 1 audit row.
        assert!(matches!(
            guarded_service.claim_next("kind-change-worker").await,
            Err(AiError::Forbidden)
        ));
        assert!(matches!(
            guarded_service.claim_next("kind-change-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_candidate_failed"
            )
            .await
            .len(),
            1
        );
        assert!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_quarantine_failed"
            )
            .await
            .is_empty()
        );

        // Mid-episode (waiter stays rotated with `claim_expires_at: Some(...)`):
        // lift the adoption-read refusal and break the waiter's run graph + inbox
        // stream so the next pass fails with `claim_quarantine_failed` instead.
        refuse.store(false, Ordering::SeqCst);
        break_waiter_run_graph(&fixture.database, waiter_row.run_id).await;
        set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

        // Pass 3: failure kind changed -> must emit a new durable quarantine-failure audit row.
        assert!(
            guarded_service
                .claim_next("kind-change-worker")
                .await
                .is_err()
        );
        let quarantine_audits = load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed",
        )
        .await;
        assert_eq!(
            quarantine_audits.len(),
            1,
            "mid-episode transition from claim_candidate_failed to claim_quarantine_failed must be audited"
        );
        assert_eq!(
            quarantine_audits[0].resource_reference,
            wait.waiter_id().0.to_string()
        );
        assert_eq!(
            quarantine_audits[0].reason_code,
            "subscription_wait_quarantine_failed"
        );

        // Pass 4: repeat quarantine failure in the same episode must NOT duplicate the audit row.
        assert!(
            guarded_service
                .claim_next("kind-change-worker")
                .await
                .is_err()
        );
        assert_eq!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_quarantine_failed"
            )
            .await
            .len(),
            1
        );
        assert_eq!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_candidate_failed"
            )
            .await
            .len(),
            1
        );
    }
}
