//! Process-local bounded broker session state and call amplification accounting.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::{
    AiApprovalRule, AiCapabilityIndexEntry, AiCapabilityIndexSetSearchResult, AiCapabilityKind,
    AiError, AiToolId, AiToolRisk, DataClassification,
};

use super::binding::AiLoadedCapabilityBinding;
use super::limits::{AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS, AiCapabilityDeliveryLimits};
#[cfg(doc)]
use super::prepare_client_deferred_continuation;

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
            .saturating_add(self.describe_calls)
            .saturating_add(self.describe_type_calls)
            .saturating_add(self.execute_calls)
    }
}

#[derive(Debug, Default)]
pub(super) struct BrokerSessionState {
    searches: VecDeque<AiCapabilityIndexSetSearchResult>,
    loaded: VecDeque<(String, AiLoadedCapabilityBinding)>,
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

    pub(super) fn brokers_static_entry(&self, entry: &AiCapabilityIndexEntry) -> bool {
        brokerable_static_entry(entry)
            && self
                .brokered_static_tools
                .contains(&entry.capability_fingerprint)
    }

    /// Exact bounds applied to retained searches, loaded bindings, and one
    /// describe planning contract.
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
    /// through [`prepare_client_deferred_continuation`].
    pub fn loaded_bindings(&self) -> Vec<AiLoadedCapabilityBinding> {
        self.state()
            .loaded
            .iter()
            .map(|(_, binding)| binding.clone())
            .collect()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, BrokerSessionState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn record_search(&self, result: AiCapabilityIndexSetSearchResult) {
        let mut state = self.state();
        state.amplification.discover_calls = state.amplification.discover_calls.saturating_add(1);
        state.searches.push_back(result);
        while state.searches.len() > usize::from(self.limits.maximum_retained_searches) {
            state.searches.pop_front();
        }
    }

    pub(super) fn candidate_search(
        &self,
        capability_id: &AiToolId,
        candidate_fingerprint: &str,
    ) -> Option<AiCapabilityIndexSetSearchResult> {
        self.state()
            .searches
            .iter()
            .rev()
            .find(|search| {
                search.candidates.iter().any(|candidate| {
                    &candidate.id == capability_id
                        && candidate.entry_fingerprint == candidate_fingerprint
                })
            })
            .cloned()
    }

    pub(super) fn record_loaded(&self, reference: String, binding: AiLoadedCapabilityBinding) {
        let mut state = self.state();
        state.amplification.describe_calls = state.amplification.describe_calls.saturating_add(1);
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
        state.searches.push_back(result);
        while state.searches.len() > usize::from(self.limits.maximum_retained_searches) {
            state.searches.pop_front();
        }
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

/// Whether index metadata admits a reviewed static tool to the fixed broker.
/// The registered descriptor is checked again before describe and execute.
pub(super) fn brokerable_static_entry(entry: &AiCapabilityIndexEntry) -> bool {
    entry.kind == AiCapabilityKind::ReviewedStatic
        && entry.risk == AiToolRisk::ReadOnly
        && entry.approval == AiApprovalRule::None
        && entry.result_classification < DataClassification::Restricted
}
