//! Run-owned delivery state for one supervised or read-only turn.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use super::broker::AiCapabilityDiscoveryBroker;
use super::definitions::{discovery_definition, fixed_broker_definitions};
use super::limits::AiCapabilityDeliveryMode;
use super::operation::AiCapabilityBrokerOperation;
use super::session::{AiCapabilityBrokerAmplification, AiCapabilityBrokerSession};
use super::session_binding::AiProviderCapabilitySessionBinding;
use super::surface::{
    AiCapabilityDeliverySurface, AiCapabilityOfferingSnapshot, AiCapabilityOfferingState,
    plan_capability_delivery, prepare_client_deferred_continuation,
};
use crate::{AiError, ModelToolDefinition, ProviderCapabilities};

/// Crate-owned capability delivery for one fenced coordinator run.
///
/// The turn owns the provider surface: it selects the delivery mode from
/// provider declarations and exact definition size, mints the exact initial
/// definitions, and installs freshly loaded definitions on a client-deferred
/// continuation. A host installs the returned definitions verbatim, so prompt
/// text, model output, and host tool authoring cannot widen the surface.
///
/// The turn is not authority. Every broker call still rehydrates the current
/// principal, reapplies current host policy, and — for execution only — passes
/// through ordinary resolver authorization.
#[derive(Clone)]
pub struct AiCapabilityDeliveryTurn {
    mode: AiCapabilityDeliveryMode,
    index_fingerprint: String,
    session_binding: AiProviderCapabilitySessionBinding,
    broker: Arc<AiCapabilityDiscoveryBroker>,
    session: AiCapabilityBrokerSession,
    static_bootstrap_tools: Arc<Vec<ModelToolDefinition>>,
    tools: Arc<Mutex<AiCapabilityOfferingState>>,
}

impl std::fmt::Debug for AiCapabilityDeliveryTurn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCapabilityDeliveryTurn")
            .field("mode", &self.mode)
            .field("index_fingerprint", &self.index_fingerprint)
            .field("binding", &self.session_binding.fingerprint())
            .finish_non_exhaustive()
    }
}

impl AiCapabilityDeliveryTurn {
    /// Selects the delivery mode and mints the exact initial surface.
    ///
    /// # Errors
    ///
    /// Returns a safe error when no provider-declared mode can represent the
    /// surface, a definition is malformed, or the retained capability-session
    /// binding does not describe the selected mode and compact index.
    pub fn select(
        provider: &ProviderCapabilities,
        index_fingerprint: &str,
        filtered_exact_definitions: Vec<ModelToolDefinition>,
        retained_definitions_frozen: bool,
        session_binding: AiProviderCapabilitySessionBinding,
        broker: Arc<AiCapabilityDiscoveryBroker>,
        session: AiCapabilityBrokerSession,
    ) -> Result<Self, AiError> {
        let static_bootstrap_tools = filtered_exact_definitions
            .iter()
            .filter(|definition| {
                session_binding
                    .static_bootstrap_tool_fingerprints()
                    .contains(&definition.fingerprint)
            })
            .cloned()
            .collect::<Vec<_>>();
        if static_bootstrap_tools.len()
            != session_binding.static_bootstrap_tool_fingerprints().len()
        {
            return Err(AiError::InvalidConfiguration(
                "capability static bootstrap binding is incomplete".to_owned(),
            ));
        }
        let surface = plan_capability_delivery(
            provider,
            index_fingerprint,
            filtered_exact_definitions,
            retained_definitions_frozen,
            session.limits(),
        )?;
        // A fixed-broker binding carries no index fingerprint: its surface is
        // catalogue-independent and describe/execute revalidate the index.
        if session_binding.delivery_mode() != surface.mode()
            || session_binding
                .capability_index_fingerprint()
                .is_some_and(|bound| bound != index_fingerprint)
        {
            return Err(AiError::InvalidConfiguration(
                "capability session binding does not match the selected surface".to_owned(),
            ));
        }
        // Only the fixed broker has the describe and execute operations a
        // static tool needs, and a tool is offered one way, never both.
        if !session.brokered_static_tools.is_empty()
            && (surface.mode() != AiCapabilityDeliveryMode::FixedBroker
                || !session
                    .brokered_static_tools
                    .is_disjoint(session_binding.static_bootstrap_tool_fingerprints()))
        {
            return Err(AiError::InvalidConfiguration(
                "brokered static tools do not match the selected surface".to_owned(),
            ));
        }
        let mut tools = surface.tools().to_vec();
        if matches!(
            surface.mode(),
            AiCapabilityDeliveryMode::ClientDeferred | AiCapabilityDeliveryMode::FixedBroker
        ) {
            tools.extend(static_bootstrap_tools.iter().cloned());
            tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        }
        let static_fingerprints = static_bootstrap_tools
            .iter()
            .map(|definition| definition.fingerprint.clone())
            .collect();
        Ok(Self {
            mode: surface.mode(),
            index_fingerprint: index_fingerprint.to_owned(),
            session_binding,
            broker,
            session,
            static_bootstrap_tools: Arc::new(static_bootstrap_tools),
            tools: Arc::new(Mutex::new(AiCapabilityOfferingState {
                tools,
                static_fingerprints,
                generation: 0,
                frozen_plans: 0,
            })),
        })
    }

    /// Coordinator-selected delivery mode for this run.
    pub const fn mode(&self) -> AiCapabilityDeliveryMode {
        self.mode
    }

    /// Exact canonical capability-index-set fingerprint bound into this surface.
    pub fn index_fingerprint(&self) -> &str {
        &self.index_fingerprint
    }

    /// Exact canonical capability-index-set fingerprint bound into this turn.
    pub fn index_set_fingerprint(&self) -> &str {
        &self.index_fingerprint
    }

    /// Immutable retained provider capability-session binding.
    pub const fn session_binding(&self) -> &AiProviderCapabilitySessionBinding {
        &self.session_binding
    }

    /// Broker used for every discover, describe, and execute dispatch.
    pub fn broker(&self) -> &Arc<AiCapabilityDiscoveryBroker> {
        &self.broker
    }

    /// Bounded process-local broker state for this run.
    pub const fn session(&self) -> &AiCapabilityBrokerSession {
        &self.session
    }

    /// Whether `admits` accepts every reviewed static tool this run may reach
    /// through the fixed broker. The coordinator uses it to hold brokered
    /// static tools to the same hierarchical rules as offered ones.
    pub(crate) fn brokered_static_tools_admitted(&self, admits: impl Fn(&str) -> bool) -> bool {
        self.session
            .brokered_static_tools
            .iter()
            .all(|fingerprint| admits(fingerprint))
    }

    /// Exact definitions a host must install in the next provider request.
    pub fn current_tools(&self) -> Vec<ModelToolDefinition> {
        self.tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tools
            .clone()
    }

    /// Returns the exact current provider surface for initial or continuation
    /// plan construction.
    ///
    /// Client-deferred discovery can replace the installed exact definitions
    /// between turns. A planner must obtain this value from the same delivery
    /// turn passed by the coordinator rather than retaining an earlier surface
    /// or reconstructing one from public fields.
    pub fn current_surface(&self) -> AiCapabilityDeliverySurface {
        let state = self.tools.lock().unwrap_or_else(PoisonError::into_inner);
        AiCapabilityDeliverySurface {
            mode: self.mode,
            tools: state.tools.clone(),
            offering: Some(AiCapabilityOfferingSnapshot {
                state: self.tools.clone(),
                generation: state.generation,
            }),
        }
    }

    pub(crate) fn require_unfrozen_static_offering(&self) -> Result<(), AiError> {
        let state = self.tools.lock().unwrap_or_else(PoisonError::into_inner);
        if state.frozen_plans != 0 {
            return Err(AiError::Conflict);
        }
        Ok(())
    }

    /// Selects the static bootstrap definitions offered on the next provider turn.
    ///
    /// Only fingerprints in the original immutable session binding may be selected. The
    /// same broker, loaded definitions and shared run state survive reduction or reoffering.
    /// This is disclosure configuration, not execution authority. Call before constructing
    /// the next plan; existing plans freeze their offered set until all plan clones are dropped.
    /// Retained providers require the SDK's confirmed cleanup and fresh-thread transition
    /// before a changed set can be installed remotely.
    ///
    /// # Errors
    /// Returns [`AiError::Forbidden`] for unsupported modes or unknown fingerprints and
    /// [`AiError::Conflict`] when a changed set would alter a frozen plan.
    pub fn set_static_bootstrap_offering(
        &self,
        selected_fingerprints: &BTreeSet<String>,
    ) -> Result<(), AiError> {
        if !matches!(
            self.mode,
            AiCapabilityDeliveryMode::FixedBroker | AiCapabilityDeliveryMode::ClientDeferred
        ) || !selected_fingerprints
            .is_subset(self.session_binding.static_bootstrap_tool_fingerprints())
        {
            return Err(AiError::Forbidden);
        }
        let mut state = self.tools.lock().unwrap_or_else(PoisonError::into_inner);
        if state.static_fingerprints == *selected_fingerprints {
            return Ok(());
        }
        if state.frozen_plans != 0 {
            return Err(AiError::Conflict);
        }
        let generation = state.generation.checked_add(1).ok_or(AiError::Conflict)?;
        let all_static = self.session_binding.static_bootstrap_tool_fingerprints();
        state
            .tools
            .retain(|definition| !all_static.contains(&definition.fingerprint));
        state.tools.extend(
            self.static_bootstrap_tools
                .iter()
                .filter(|definition| selected_fingerprints.contains(&definition.fingerprint))
                .cloned(),
        );
        state
            .tools
            .sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        state.static_fingerprints = selected_fingerprints.clone();
        state.generation = generation;
        Ok(())
    }

    /// Returns this delivery with its broker session bound to the classified
    /// coordinator's rules for brokered mutations
    /// ([`AiCapabilityBrokerSession::bind_mutation_rules`]). Only the
    /// returned delivery carries them; the turn it was cloned from, and any
    /// other clone, stays closed to mutations.
    pub(crate) fn with_mutation_rules(
        mut self,
        rules: &crate::AiResolvedRuleSet,
    ) -> Result<Self, AiError> {
        self.session = self.session.bind_mutation_rules(rules)?;
        Ok(self)
    }

    /// Exact crate-authored definition of one broker operation in this
    /// turn's delivery mode, or `None` when the mode does not offer it.
    ///
    /// The fixed broker's definitions are catalogue-independent; the
    /// client-deferred discovery definition stays bound to the index.
    pub(crate) fn broker_definition(
        &self,
        operation: AiCapabilityBrokerOperation,
    ) -> Option<ModelToolDefinition> {
        match self.mode {
            AiCapabilityDeliveryMode::FixedBroker => fixed_broker_definitions()
                .into_iter()
                .find(|definition| definition.tool_id == operation.tool_id()),
            AiCapabilityDeliveryMode::ClientDeferred => (operation
                == AiCapabilityBrokerOperation::Discover)
                .then(|| discovery_definition(Some(&self.index_fingerprint))),
            AiCapabilityDeliveryMode::EagerExact | AiCapabilityDeliveryMode::ProviderDeferred => {
                None
            }
        }
    }

    /// Whether an offered definition set is exactly the crate-owned surface.
    pub fn matches_offered_tools(&self, offered: &[ModelToolDefinition]) -> bool {
        let current = self.current_tools();
        current.len() == offered.len()
            && current
                .iter()
                .zip(offered.iter())
                .all(|(expected, actual)| expected == actual)
    }

    /// Whether another turn carries the exact same in-process run state.
    ///
    /// Matching fingerprints alone are insufficient on a continuation: a host
    /// must carry forward the crate-owned broker session and installed surface
    /// rather than recreate empty state under the same public configuration.
    pub(crate) fn shares_run_state(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.index_fingerprint == other.index_fingerprint
            && self.session_binding == other.session_binding
            && Arc::ptr_eq(&self.broker, &other.broker)
            && Arc::ptr_eq(&self.session.inner, &other.session.inner)
            && Arc::ptr_eq(&self.static_bootstrap_tools, &other.static_bootstrap_tools)
            && Arc::ptr_eq(&self.tools, &other.tools)
    }

    /// Whether the run currently needs freshly loaded exact definitions
    /// installed on the next continuation.
    pub fn requires_deferred_installation(&self) -> bool {
        self.mode == AiCapabilityDeliveryMode::ClientDeferred
            && self.session.deferred_installation_pending()
    }

    /// Installs the exact freshly loaded definitions for the next
    /// client-deferred continuation and returns the complete new surface.
    ///
    /// Discovery remains offered so a run can keep loading capabilities. Only
    /// definitions matching a crate-owned loaded binding are installed;
    /// unrelated catalogue definitions cannot be smuggled in.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the run is client-deferred and every
    /// supplied definition matches exactly one current loaded binding within
    /// the configured selection count.
    pub(crate) fn install_deferred_definitions(
        &self,
        exact_definitions: Vec<ModelToolDefinition>,
    ) -> Result<Vec<ModelToolDefinition>, AiError> {
        if self.mode != AiCapabilityDeliveryMode::ClientDeferred {
            return Err(AiError::Forbidden);
        }
        let loaded = self.session.loaded_bindings();
        let installed = prepare_client_deferred_continuation(
            &loaded,
            exact_definitions,
            self.session.limits(),
        )?;
        let mut current = self.tools.lock().unwrap_or_else(PoisonError::into_inner);
        if current.frozen_plans != 0 {
            return Err(AiError::Conflict);
        }
        let generation = current.generation.checked_add(1).ok_or(AiError::Conflict)?;
        let mut tools = vec![discovery_definition(Some(&self.index_fingerprint))];
        tools.extend(
            self.static_bootstrap_tools
                .iter()
                .filter(|definition| {
                    current
                        .static_fingerprints
                        .contains(&definition.fingerprint)
                })
                .cloned(),
        );
        tools.extend(installed);
        tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        current.tools.clone_from(&tools);
        current.generation = generation;
        self.session.complete_deferred_installation();
        Ok(tools)
    }

    /// Observed broker turn/call amplification for host-side run sizing.
    pub fn amplification(&self) -> AiCapabilityBrokerAmplification {
        self.session.amplification()
    }
}
