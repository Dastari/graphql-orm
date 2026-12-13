//! Bounded process-local broker state for one fenced run.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::admission::{brokerable_static_entry, brokered_mutation_binding};
use super::candidates::IssuedSearch;
use super::constants::{
    AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS, AI_CAPABILITY_MAXIMUM_CONTINUATIONS,
};
use super::continuation::BrokerContinuation;
use super::limits::AiCapabilityDeliveryLimits;
use super::loaded_binding::AiLoadedCapabilityBinding;
use crate::{
    AiApprovalRule, AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSetSearchResult,
    AiCapabilityKind, AiError, AiToolId, DataClassification,
};

/// Observed broker turn/call amplification for one fenced run.
///
/// A novel capability costs one discover, one describe, and one execute call,
/// while a loaded capability costs one execute call. Completed-turn adapters
/// need one continuation provider turn per result; an in-turn dynamic-tool
/// adapter can perform the same broker calls inside one provider turn. These
/// counters measure application-tool calls, not provider turns.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AiCapabilityBrokerAmplification {
    /// Accepted discovery calls.
    pub discover_calls: u32,
    /// Accepted browse calls.
    #[serde(default)]
    pub browse_calls: u32,
    /// Accepted describe calls.
    pub describe_calls: u32,
    /// Accepted describe-type calls.
    #[serde(default)]
    pub describe_type_calls: u32,
    /// Accepted execute calls.
    pub execute_calls: u32,
}

impl AiCapabilityBrokerAmplification {
    /// Total accepted broker calls.
    pub const fn total_calls(self) -> u32 {
        self.discover_calls
            .saturating_add(self.browse_calls)
            .saturating_add(self.describe_calls)
            .saturating_add(self.describe_type_calls)
            .saturating_add(self.execute_calls)
    }
}

#[derive(Debug, Default)]
pub(super) struct BrokerSessionState {
    /// Retained discover and browse results, each with the references it
    /// issued.
    pub(super) searches: VecDeque<IssuedSearch>,
    loaded: VecDeque<(String, AiLoadedCapabilityBinding)>,
    continuations: VecDeque<(String, BrokerContinuation)>,
    deferred_installation_pending: bool,
    amplification: AiCapabilityBrokerAmplification,
}

/// Bounded process-local broker state for one fenced run.
///
/// The state retains only crate-owned discovery results and short-lived loaded
/// bindings so a later describe or execute can be matched to an exact earlier
/// candidate. It is never a durable authority and never substitutes for the
/// published default-deny catalogue: losing it fails the next describe or
/// execute closed with a bounded retryable stale-selection outcome and the
/// model rediscovers unless the broker has a matching unexpired discovery cache entry.
#[derive(Clone, Debug)]
pub struct AiCapabilityBrokerSession {
    pub(super) inner: Arc<Mutex<BrokerSessionState>>,
    pub(super) limits: AiCapabilityDeliveryLimits,
    pub(super) brokered_static_tools: Arc<BTreeSet<String>>,
    pub(super) inline_describe_schema: bool,
    pub(super) scoped_discovery_descriptions: bool,
    pub(super) brokered_mutations: bool,
    /// Hierarchical rules a classified coordinator bound for brokered
    /// mutations. Without them no mutation is discoverable or executable.
    ///
    /// A value, not shared state: binding returns a new session for the
    /// classified turn alone, so a clone taken before binding, or one a
    /// read-only plan holds, never inherits another plan's rules.
    pub(super) mutation_rules: Option<Arc<crate::AiResolvedRuleSet>>,
    pub(super) brokered_subscriptions: bool,
    pub(super) changed_where_ceiling: DataClassification,
}

impl AiCapabilityBrokerSession {
    /// Creates bounded broker state for one fenced run.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for invalid delivery limits.
    pub fn new(limits: AiCapabilityDeliveryLimits) -> Result<Self, AiError> {
        limits.validate()?;
        Ok(Self {
            inner: Arc::new(Mutex::new(BrokerSessionState::default())),
            limits,
            brokered_static_tools: Arc::new(BTreeSet::new()),
            inline_describe_schema: false,
            scoped_discovery_descriptions: false,
            brokered_mutations: false,
            mutation_rules: None,
            brokered_subscriptions: false,
            changed_where_ceiling: DataClassification::Public,
        })
    }

    /// Admits the listed reviewed static read tools to this run's fixed
    /// broker, by exact descriptor fingerprint.
    ///
    /// A brokered static tool is found with discover, loaded with describe
    /// and run with execute, like a generated query. It is not a provider
    /// definition, so it does not count against the 128 exact static
    /// bootstrap fingerprints of a retained provider session, and changing
    /// this list never changes the session binding. Offer a tool either as a
    /// bootstrap definition or through the broker, not both.
    ///
    /// The list is run configuration, not authority. Each brokered call still
    /// rehydrates the principal, applies host capability policy to the exact
    /// index entry at discover, describe and execute, and then runs through
    /// ordinary tool authorization and the tool's static disclosure schema.
    /// The exact-definition review contract is kept: the fingerprint must
    /// equal the indexed and the registered descriptor fingerprint at every
    /// step, or the call fails closed.
    ///
    /// Only an approval-free, read-only, idempotent application query whose
    /// maximum classification is below `Restricted` and which declares no
    /// result media can be brokered. A listed tool that is anything else is
    /// never discoverable and never executable through the broker; keep it a
    /// bootstrap definition. A brokered call carries no
    /// [`crate::AiToolExecutionProvenance`], so a host executor that requires
    /// provenance refuses it.
    ///
    /// Build the list from the same current hierarchical rules as the turn:
    /// the coordinator refuses a turn whose rules do not admit every listed
    /// fingerprint as an approval-free read tool.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for a malformed fingerprint
    /// or more than [`AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS`] entries.
    pub fn with_brokered_static_tools(
        mut self,
        descriptor_fingerprints: BTreeSet<String>,
    ) -> Result<Self, AiError> {
        if descriptor_fingerprints.len() > AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS
            || descriptor_fingerprints
                .iter()
                .any(|fingerprint| !crate::valid_sha256(fingerprint))
        {
            return Err(AiError::InvalidConfiguration(
                "brokered static tool binding is invalid".to_owned(),
            ));
        }
        self.brokered_static_tools = Arc::new(descriptor_fingerprints);
        Ok(self)
    }

    /// Exact descriptor fingerprints of the reviewed static tools this run
    /// may reach through the fixed broker.
    pub fn brokered_static_tool_fingerprints(&self) -> &BTreeSet<String> {
        &self.brokered_static_tools
    }

    /// Makes describe also return each operation's complete inline compact
    /// plan schema as `planSchema`, beside its signature.
    ///
    /// By default describe returns only compact typed signatures and the
    /// model expands named types with `describe_type`. Use the inline form
    /// only for a model that cannot follow a type name. The schema is dropped
    /// again when the description would exceed
    /// [`AiCapabilityDeliveryLimits::maximum_describe_bytes`].
    #[must_use]
    pub const fn with_inline_describe_schema(mut self) -> Self {
        self.inline_describe_schema = true;
        self
    }

    /// Whether describe also returns the inline compact plan schema.
    pub const fn uses_inline_describe_schema(&self) -> bool {
        self.inline_describe_schema
    }

    /// Enables compact descriptions for simple ID reads in scoped fixed-broker discovery.
    ///
    /// The caller supplies an exact `namespace` and `entityOrClass`, uses
    /// `kind: "generated_entity"`, and allows at least two results so a single
    /// admitted match is unambiguous. Describe remains available for every
    /// candidate. This setting changes neither the offered tool definitions
    /// nor retained session identity.
    #[must_use]
    pub const fn with_scoped_discovery_descriptions(mut self) -> Self {
        self.scoped_discovery_descriptions = true;
        self
    }

    pub(super) fn brokers_static_entry(&self, entry: &AiCapabilityIndexEntry) -> bool {
        brokerable_static_entry(entry)
            && self
                .brokered_static_tools
                .contains(&entry.capability_fingerprint)
    }

    /// Lets this run's fixed broker also discover, describe and resolve
    /// generated mutations.
    ///
    /// Opting in grants nothing by itself. A mutation is reachable only when
    /// a classified supervised coordinator that can route consequential
    /// calls binds its hierarchical rules to this session, and only while
    /// those rules admit the mutation's exact capability fingerprint at its
    /// reviewed classification: an approval-required mutation as a one-shot
    /// supervised write, an automatic one as an approval-free autonomous
    /// write. A prohibited mutation is never offered. The read-only
    /// coordinator binds no rules, so through it no mutation is ever
    /// discovered, described or executed.
    ///
    /// Execute only resolves a mutation: it returns the exact capability
    /// and closed plan, and the coordinator classifies, rule-checks,
    /// approves and runs that resolved mutation exactly as it would the
    /// direct definition, with every ordinary resolver authorization check.
    #[must_use]
    pub fn with_brokered_mutations(mut self) -> Self {
        self.brokered_mutations = true;
        self
    }

    /// Whether this session lets its fixed broker reach generated mutations.
    pub const fn brokers_mutations(&self) -> bool {
        self.brokered_mutations
    }

    /// Returns this session bound to the classified coordinator's current
    /// rules for brokered mutations. The returned value alone carries them:
    /// this session, and every clone taken from it, stays unbound. Binding a
    /// session already bound to rules with a different fingerprint is a
    /// conflict. A session that does not broker mutations is returned
    /// unchanged.
    pub(crate) fn bind_mutation_rules(
        &self,
        rules: &crate::AiResolvedRuleSet,
    ) -> Result<Self, AiError> {
        if !self.brokered_mutations {
            return Ok(self.clone());
        }
        if self
            .mutation_rules
            .as_ref()
            .is_some_and(|current| current.fingerprint() != rules.fingerprint())
        {
            return Err(AiError::Conflict);
        }
        let mut bound = self.clone();
        bound.mutation_rules = Some(Arc::new(rules.clone()));
        Ok(bound)
    }

    /// Fingerprint of the rules bound for brokered mutations, if any.
    pub(crate) fn mutation_rule_fingerprint(&self) -> Option<&str> {
        self.mutation_rules
            .as_ref()
            .map(|rules| rules.fingerprint())
    }

    /// Whether the bound rules admit this generated mutation entry at its
    /// reviewed classification.
    pub(super) fn brokers_mutation_entry(
        &self,
        index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
    ) -> bool {
        entry.kind == AiCapabilityKind::GeneratedMutation
            && index.mutations_checked_against_finished_schema()
            && self.brokers_mutation(&entry.capability_fingerprint, entry.approval)
    }

    /// Whether the bound rules admit a generated mutation with this exact
    /// capability fingerprint at the reviewed classification `approval`.
    fn brokers_mutation(&self, capability_fingerprint: &str, approval: AiApprovalRule) -> bool {
        if !self.brokered_mutations {
            return false;
        }
        let Some(binding) = brokered_mutation_binding(approval) else {
            return false;
        };
        self.mutation_rules.as_ref().is_some_and(|rules| {
            rules.constrain_tool(capability_fingerprint, binding.0, binding.1) == Some(binding.1)
        })
    }

    /// Lets this run's fixed broker also discover, describe and resolve
    /// generated replayable subscriptions as durable waits.
    ///
    /// Opt in only when the host routes a broker execute that resolves to a
    /// subscription to
    /// [`crate::OrmAiSubscriptionWaitService::register_wait`], with this
    /// delivery attached to the registration context
    /// ([`crate::AiSubscriptionWaitRegistrationContext::with_capability_delivery`]).
    /// Use [`Self::holds_loaded_subscription`] to recognize such a call.
    /// Both coordinators refuse it on their read path with the fixed
    /// correction [`AI_CAPABILITY_SUBSCRIPTION_UNROUTED`](super::AI_CAPABILITY_SUBSCRIPTION_UNROUTED), so nothing waits
    /// or runs there.
    ///
    /// Opting in grants nothing by itself. Only subscriptions of an index
    /// compiled in process from a typed subscription catalogue are admitted
    /// ([`AiCapabilityIndex::subscriptions_checked_against_finished_schema`]);
    /// that compiler refuses any root that takes a `@transientInput`
    /// argument. Host capability policy still decides each entry at
    /// discover, browse, describe and execute. Execute only resolves a
    /// subscription to its exact capability and closed plan. The wait
    /// service classifies the **resolved** subscription by its own
    /// fingerprint, applies current rules, principal, session, target and
    /// source authorization, and rechecks them at every claim and adoption.
    #[must_use]
    pub fn with_brokered_subscriptions(mut self) -> Self {
        self.brokered_subscriptions = true;
        self
    }

    /// Sets the maximum classification of a Changed predicate the provider
    /// may use in this broker turn. Defaults to Public. `Secret` is clamped
    /// to `Restricted`, and the runtime also clamps this ceiling to its
    /// [`crate::AiDeploymentEgressBoundary::maximum_classification`] during
    /// broker describe and wait registration. Hosts must still bind a ceiling
    /// no higher than the destination's current egress policy; if egress
    /// refuses an outcome class at delivery, the wait closes with terminal
    /// code `subscription_egress_denied`. Exact result egress authorization
    /// still applies to every outcome.
    #[must_use]
    pub fn with_changed_where_ceiling(mut self, ceiling: DataClassification) -> Self {
        self.changed_where_ceiling = ceiling.min(DataClassification::Restricted);
        self
    }

    pub(crate) fn changed_where_ceiling(&self) -> DataClassification {
        self.changed_where_ceiling
    }

    /// Whether this session lets its fixed broker reach generated
    /// subscriptions.
    pub const fn brokers_subscriptions(&self) -> bool {
        self.brokered_subscriptions
    }

    /// Whether this generated subscription entry is admitted: the session
    /// opted in and the index was compiled in process from a typed
    /// subscription catalogue.
    pub(super) fn brokers_subscription_entry(
        &self,
        index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
    ) -> bool {
        entry.kind == AiCapabilityKind::GeneratedSubscription
            && self.brokered_subscriptions
            && index.subscriptions_checked_against_finished_schema()
    }

    /// Whether `arguments` name a loaded reference this session holds for a
    /// generated subscription.
    ///
    /// This is a routing hint only: a host uses it to send a broker execute
    /// to [`crate::OrmAiSubscriptionWaitService::register_wait`] instead of
    /// the read path. It authorizes nothing, and registration repeats every
    /// check.
    pub fn holds_loaded_subscription(&self, arguments: &serde_json::Value) -> bool {
        self.brokered_subscriptions
            && arguments
                .get("loadedReference")
                .and_then(serde_json::Value::as_str)
                .and_then(|reference| self.loaded(reference))
                .is_some_and(|loaded| {
                    loaded.capability_kind == AiCapabilityKind::GeneratedSubscription
                })
    }

    /// Whether this run's broker reaches a held candidate, decided from the
    /// candidate alone, before any current-index lookup. Describe applies
    /// it first, so a candidate this run may not reach is the same stale
    /// selection whether or not the catalogue has since changed.
    pub(super) fn brokers_candidate(&self, candidate: &crate::AiCapabilitySearchCandidate) -> bool {
        match candidate.kind {
            AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery => true,
            AiCapabilityKind::ReviewedStatic => self
                .brokered_static_tools
                .contains(&candidate.capability_fingerprint),
            AiCapabilityKind::GeneratedMutation => {
                self.brokers_mutation(&candidate.capability_fingerprint, candidate.approval)
            }
            AiCapabilityKind::GeneratedSubscription => self.brokered_subscriptions,
        }
    }

    /// Whether `arguments` name a loaded reference this session holds for a
    /// generated mutation. This is a routing hint only: it authorizes
    /// nothing, and the execute it routes repeats every check.
    pub(crate) fn holds_loaded_mutation(&self, arguments: &serde_json::Value) -> bool {
        arguments
            .get("loadedReference")
            .and_then(serde_json::Value::as_str)
            .and_then(|reference| self.loaded(reference))
            .is_some_and(|loaded| loaded.capability_kind == AiCapabilityKind::GeneratedMutation)
    }

    /// Whether this session's own configuration reaches a loaded binding: a
    /// generated read, a brokered static tool of this exact fingerprint, a
    /// mutation its bound rules admit at the reviewed approval it was loaded
    /// with, or a subscription when the session brokers subscriptions.
    /// Current index, policy and rules are checked again before execution.
    pub(super) fn reaches_loaded_kind(&self, loaded: &AiLoadedCapabilityBinding) -> bool {
        match loaded.capability_kind {
            AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery => true,
            AiCapabilityKind::ReviewedStatic => self
                .brokered_static_tools
                .contains(&loaded.capability_fingerprint),
            AiCapabilityKind::GeneratedMutation => {
                self.brokers_mutation(&loaded.capability_fingerprint, loaded.approval)
            }
            AiCapabilityKind::GeneratedSubscription => self.brokered_subscriptions,
        }
    }

    /// Whether this run's broker reaches the entry at all: a generated read,
    /// a brokered static tool, an admitted generated mutation or an admitted
    /// generated subscription.
    pub(super) fn brokers_entry(
        &self,
        index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
    ) -> bool {
        matches!(
            entry.kind,
            AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery
        ) || self.brokers_static_entry(entry)
            || self.brokers_mutation_entry(index, entry)
            || self.brokers_subscription_entry(index, entry)
    }

    /// Exact bounds applied to retained searches, loaded bindings, and each
    /// serialized metadata response.
    pub const fn limits(&self) -> AiCapabilityDeliveryLimits {
        self.limits
    }

    /// Current accepted broker call counts for host-side run sizing.
    pub fn amplification(&self) -> AiCapabilityBrokerAmplification {
        self.state().amplification
    }

    /// Loaded bindings still retained for this run.
    ///
    /// The count is bounded by
    /// [`AiCapabilityDeliveryLimits::maximum_loaded_bindings`].
    pub fn loaded_binding_count(&self) -> usize {
        self.state().loaded.len()
    }

    /// Exact currently loaded bindings in load order.
    ///
    /// A client-deferred continuation installs exactly these capabilities
    /// through [`prepare_client_deferred_continuation`](super::prepare_client_deferred_continuation).
    pub fn loaded_bindings(&self) -> Vec<AiLoadedCapabilityBinding> {
        self.state()
            .loaded
            .iter()
            .map(|(_, binding)| binding.clone())
            .collect()
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, BrokerSessionState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn record_search(&self, issued: IssuedSearch) {
        let mut state = self.state();
        state.amplification.discover_calls = state.amplification.discover_calls.saturating_add(1);
        self.retain_search(&mut state, issued);
    }

    /// Retains one issued search with its references. Evicting a search
    /// evicts its references with it, so a reference resolves only while
    /// the exact snapshot it was issued with is retained.
    fn retain_search(&self, state: &mut BrokerSessionState, issued: IssuedSearch) {
        state.searches.push_back(issued);
        while state.searches.len() > usize::from(self.limits.maximum_retained_searches) {
            state.searches.pop_front();
        }
    }

    /// The exact snapshot, and the visible fingerprint, behind one opaque
    /// candidate reference that this session issued for `capability_id`
    /// under exactly `fence`.
    pub(super) fn issued_reference(
        &self,
        capability_id: &AiToolId,
        reference: &str,
        fence: &str,
    ) -> Option<(Arc<AiCapabilityIndexSetSearchResult>, String)> {
        self.state()
            .searches
            .iter()
            .rev()
            .find_map(|issued| issued.resolve(capability_id, reference, fence))
    }

    /// Replaces the binding held under `binding`'s reference, after a
    /// hidden-only refresh.
    pub(super) fn replace_loaded(&self, binding: AiLoadedCapabilityBinding) {
        let mut state = self.state();
        if let Some((_, held)) = state
            .loaded
            .iter_mut()
            .find(|(reference, _)| reference == &binding.reference)
        {
            *held = binding;
        }
    }

    pub(super) fn record_loaded(&self, binding: AiLoadedCapabilityBinding, described: bool) {
        let reference = binding.audit_reference();
        let mut state = self.state();
        if described {
            state.amplification.describe_calls =
                state.amplification.describe_calls.saturating_add(1);
        }
        state.loaded.retain(|(existing, _)| existing != &reference);
        state.loaded.push_back((reference, binding));
        while state.loaded.len() > usize::from(self.limits.maximum_loaded_bindings) {
            state.loaded.pop_front();
        }
    }

    pub(super) fn record_deferred_search(
        &self,
        result: AiCapabilityIndexSetSearchResult,
        loaded: Vec<(String, AiLoadedCapabilityBinding)>,
    ) {
        let mut state = self.state();
        state.amplification.discover_calls = state.amplification.discover_calls.saturating_add(1);
        // Client-deferred discovery issues no references; its candidates
        // are loaded at once.
        self.retain_search(
            &mut state,
            IssuedSearch {
                fence: String::new(),
                search: Arc::new(result),
                references: Vec::new(),
            },
        );
        state.loaded = loaded.into();
        state.deferred_installation_pending = true;
    }

    pub(super) fn deferred_installation_pending(&self) -> bool {
        self.state().deferred_installation_pending
    }

    pub(super) fn complete_deferred_installation(&self) {
        self.state().deferred_installation_pending = false;
    }

    pub(super) fn loaded(&self, reference: &str) -> Option<AiLoadedCapabilityBinding> {
        self.state()
            .loaded
            .iter()
            .find(|(existing, _)| existing == reference)
            .map(|(_, binding)| binding.clone())
    }

    pub(super) fn record_browse(&self, issued: Option<IssuedSearch>) {
        let mut state = self.state();
        state.amplification.browse_calls = state.amplification.browse_calls.saturating_add(1);
        if let Some(issued) = issued {
            self.retain_search(&mut state, issued);
        }
    }

    pub(super) fn record_continuation(&self, handle: String, continuation: BrokerContinuation) {
        let mut state = self.state();
        state.continuations.push_back((handle, continuation));
        while state.continuations.len() > AI_CAPABILITY_MAXIMUM_CONTINUATIONS {
            state.continuations.pop_front();
        }
    }

    pub(super) fn continuation(&self, handle: &str) -> Option<BrokerContinuation> {
        self.state()
            .continuations
            .iter()
            .find(|(existing, _)| existing == handle)
            .map(|(_, continuation)| continuation.clone())
    }

    /// Continuation handles still retained for this run, at most
    /// [`AI_CAPABILITY_MAXIMUM_CONTINUATIONS`].
    pub fn continuation_count(&self) -> usize {
        self.state().continuations.len()
    }

    pub(super) fn record_execute(&self) {
        let mut state = self.state();
        state.amplification.execute_calls = state.amplification.execute_calls.saturating_add(1);
    }

    pub(super) fn record_describe_type(&self) {
        let mut state = self.state();
        state.amplification.describe_type_calls =
            state.amplification.describe_type_calls.saturating_add(1);
    }
}
