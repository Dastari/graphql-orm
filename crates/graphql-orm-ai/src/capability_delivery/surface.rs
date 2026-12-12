//! Delivery mode selection, the exact initial tool surface and its offering freeze.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use super::constants::{
    AI_CAPABILITY_DESCRIBE_TOOL_ID, AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
    AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID,
};
use super::definitions::{discovery_definition, fixed_broker_definitions};
use super::limits::{AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode};
use super::loaded_binding::AiLoadedCapabilityBinding;
use crate::{AiError, ModelToolDefinition, ProviderCapabilities};

/// Coordinator-selected exact capability delivery decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AiCapabilityDeliveryDecision {
    pub(super) mode: AiCapabilityDeliveryMode,
}

impl AiCapabilityDeliveryDecision {
    /// Selected reviewed mode.
    pub const fn mode(self) -> AiCapabilityDeliveryMode {
        self.mode
    }
}

/// Exact initial tool surface produced for one coordinator-selected mode.
#[derive(Clone, Debug)]
pub struct AiCapabilityDeliverySurface {
    pub(super) mode: AiCapabilityDeliveryMode,
    pub(super) tools: Vec<ModelToolDefinition>,
    pub(super) offering: Option<AiCapabilityOfferingSnapshot>,
}

#[derive(Debug)]
pub(super) struct AiCapabilityOfferingState {
    pub(super) tools: Vec<ModelToolDefinition>,
    pub(super) static_fingerprints: BTreeSet<String>,
    pub(super) generation: u64,
    pub(super) frozen_plans: usize,
}

#[derive(Clone, Debug)]
pub(super) struct AiCapabilityOfferingSnapshot {
    pub(super) state: Arc<Mutex<AiCapabilityOfferingState>>,
    pub(super) generation: u64,
}

impl PartialEq for AiCapabilityDeliverySurface {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode && self.tools == other.tools
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AiCapabilityOfferingPlanGuard(Arc<AiCapabilityOfferingPlanFreeze>);

#[derive(Debug)]
struct AiCapabilityOfferingPlanFreeze {
    state: Arc<Mutex<AiCapabilityOfferingState>>,
    generation: u64,
}

impl Drop for AiCapabilityOfferingPlanFreeze {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.frozen_plans = state.frozen_plans.saturating_sub(1);
    }
}

impl AiCapabilityOfferingPlanGuard {
    pub(crate) fn validate(&self) -> Result<(), AiError> {
        let state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.generation != self.0.generation {
            return Err(AiError::Conflict);
        }
        Ok(())
    }
}

impl AiCapabilityDeliverySurface {
    /// Selected mode.
    pub const fn mode(&self) -> AiCapabilityDeliveryMode {
        self.mode
    }

    /// Exact initial provider definitions. Client-deferred mode contains only
    /// discovery; provider-deferred mode contains filtered definitions marked
    /// for native deferred loading. A run-owned surface returned by
    /// [`AiCapabilityDeliveryTurn::current_surface`](super::AiCapabilityDeliveryTurn::current_surface) also retains the exact
    /// static bootstrap definitions fingerprinted into its session binding.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    pub(crate) fn freeze_offering(&self) -> Result<Option<AiCapabilityOfferingPlanGuard>, AiError> {
        let Some(snapshot) = &self.offering else {
            return Ok(None);
        };
        let mut state = snapshot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.generation != snapshot.generation || state.tools != self.tools {
            return Err(AiError::Conflict);
        }
        state.frozen_plans = state.frozen_plans.checked_add(1).ok_or(AiError::Conflict)?;
        Ok(Some(AiCapabilityOfferingPlanGuard(Arc::new(
            AiCapabilityOfferingPlanFreeze {
                state: snapshot.state.clone(),
                generation: snapshot.generation,
            },
        ))))
    }
}

/// Builds the exact initial capability surface after host filtering.
///
/// Provider-deferred definitions are only the already-authorized candidates;
/// provider-native search therefore cannot discover a hidden or unauthorized
/// definition. Search and registration remain non-authoritative at execution.
///
/// # Errors
///
/// Rejects malformed index fingerprints, duplicate IDs/names, or malformed
/// exact definitions.
pub fn prepare_capability_delivery_surface(
    decision: AiCapabilityDeliveryDecision,
    index_fingerprint: &str,
    mut filtered_exact_definitions: Vec<ModelToolDefinition>,
) -> Result<AiCapabilityDeliverySurface, AiError> {
    if !crate::valid_sha256(index_fingerprint) {
        return Err(AiError::InvalidConfiguration(
            "capability delivery index fingerprint is invalid".to_owned(),
        ));
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for definition in &filtered_exact_definitions {
        definition.validate().map_err(|_| {
            AiError::InvalidConfiguration("capability definition is invalid".to_owned())
        })?;
        if matches!(
            definition.tool_id.as_str(),
            AI_CAPABILITY_DISCOVER_TOOL_ID
                | AI_CAPABILITY_DESCRIBE_TOOL_ID
                | AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID
                | AI_CAPABILITY_EXECUTE_TOOL_ID
        ) {
            return Err(AiError::InvalidConfiguration(
                "application definitions use a reserved capability-broker ID".to_owned(),
            ));
        }
        if !ids.insert(definition.tool_id.as_str())
            || !names.insert(definition.provider_name.as_str())
        {
            return Err(AiError::InvalidConfiguration(
                "capability definitions are ambiguous".to_owned(),
            ));
        }
    }
    filtered_exact_definitions.sort_by(|left, right| {
        left.tool_id
            .cmp(&right.tool_id)
            .then_with(|| left.provider_name.cmp(&right.provider_name))
    });
    let tools = match decision.mode {
        AiCapabilityDeliveryMode::EagerExact => filtered_exact_definitions,
        AiCapabilityDeliveryMode::ProviderDeferred => filtered_exact_definitions
            .into_iter()
            .map(|mut definition| {
                definition.defer_loading = true;
                definition
            })
            .collect(),
        AiCapabilityDeliveryMode::ClientDeferred => {
            vec![discovery_definition(Some(index_fingerprint))]
        }
        AiCapabilityDeliveryMode::FixedBroker => fixed_broker_definitions(),
    };
    Ok(AiCapabilityDeliverySurface {
        mode: decision.mode,
        tools,
        offering: None,
    })
}

/// Selects only exact freshly loaded definitions for the next client-deferred
/// continuation. Unrelated catalogue definitions cannot be installed.
///
/// # Errors
///
/// Rejects count overflow, duplicates, malformed definitions, or any mismatch
/// between a crate-owned loaded binding and the supplied exact definition.
pub fn prepare_client_deferred_continuation(
    loaded: &[AiLoadedCapabilityBinding],
    mut exact_definitions: Vec<ModelToolDefinition>,
    limits: AiCapabilityDeliveryLimits,
) -> Result<Vec<ModelToolDefinition>, AiError> {
    if loaded.len() != exact_definitions.len()
        || loaded.len() > usize::from(limits.maximum_deferred_definitions)
    {
        return Err(AiError::InvalidInput(
            "deferred capability selection is invalid".to_owned(),
        ));
    }
    for definition in &mut exact_definitions {
        definition
            .validate()
            .map_err(|_| AiError::InvalidInput("deferred definition is invalid".to_owned()))?;
        definition.defer_loading = false;
        let matches = loaded.iter().filter(|binding| {
            binding.capability_id.as_str() == definition.tool_id
                && binding.capability_fingerprint == definition.fingerprint
        });
        if matches.count() != 1 {
            return Err(AiError::Forbidden);
        }
    }
    exact_definitions.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    if exact_definitions
        .windows(2)
        .any(|pair| pair[0].tool_id == pair[1].tool_id)
    {
        return Err(AiError::InvalidInput(
            "deferred capability selection is ambiguous".to_owned(),
        ));
    }
    Ok(exact_definitions)
}

/// Selects the safest admissible delivery mode from provider declarations and
/// exact definition size. Prompt text cannot influence this decision.
///
/// Above the eager limits a provider that supports both `ProviderDeferred`
/// and `FixedBroker` gets the constant-size fixed broker by default, so no
/// selected mode's request size grows with the catalogue. Clear
/// [`AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces`] to
/// keep native deferred loading. The selected mode is part of the retained
/// session binding, so changing it rebinds retained sessions.
///
/// # Errors
///
/// Returns a configuration error when no provider-declared mode can represent
/// the requested surface.
pub fn select_capability_delivery_mode(
    provider: &ProviderCapabilities,
    exact_definition_count: usize,
    exact_definition_bytes: usize,
    retained_definitions_frozen: bool,
    limits: AiCapabilityDeliveryLimits,
) -> Result<AiCapabilityDeliveryDecision, AiError> {
    limits.validate()?;
    let supported = &provider.capability_delivery_modes;
    let eager_fits = exact_definition_count <= usize::from(limits.maximum_eager_definitions)
        && exact_definition_bytes <= limits.maximum_eager_definition_bytes as usize;
    let selected = if retained_definitions_frozen
        && supported.contains(&AiCapabilityDeliveryMode::FixedBroker)
    {
        Some(AiCapabilityDeliveryMode::FixedBroker)
    } else if eager_fits && supported.contains(&AiCapabilityDeliveryMode::EagerExact) {
        Some(AiCapabilityDeliveryMode::EagerExact)
    } else if supported.contains(&AiCapabilityDeliveryMode::ProviderDeferred) {
        if limits.prefer_fixed_broker_for_large_surfaces
            && !eager_fits
            && supported.contains(&AiCapabilityDeliveryMode::FixedBroker)
        {
            // Never choose a mode whose request size grows with the
            // catalogue while a constant-size one is available.
            Some(AiCapabilityDeliveryMode::FixedBroker)
        } else {
            Some(AiCapabilityDeliveryMode::ProviderDeferred)
        }
    } else if !retained_definitions_frozen
        && supported.contains(&AiCapabilityDeliveryMode::ClientDeferred)
    {
        Some(AiCapabilityDeliveryMode::ClientDeferred)
    } else if supported.contains(&AiCapabilityDeliveryMode::FixedBroker) {
        Some(AiCapabilityDeliveryMode::FixedBroker)
    } else {
        None
    };
    selected
        .map(|mode| AiCapabilityDeliveryDecision { mode })
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "provider has no admissible capability delivery mode".to_owned(),
            )
        })
}

/// Canonical serialized byte cost of one exact definition set.
///
/// This is the measurement `select_capability_delivery_mode` compares against
/// [`AiCapabilityDeliveryLimits::maximum_eager_definition_bytes`].
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] when a definition cannot be
/// canonically serialized.
pub fn capability_definition_bytes(definitions: &[ModelToolDefinition]) -> Result<usize, AiError> {
    let mut total = 0usize;
    for definition in definitions {
        let encoded = serde_json::to_vec(definition).map_err(|_| {
            AiError::InvalidConfiguration("capability definition is invalid".to_owned())
        })?;
        total = total.checked_add(encoded.len()).ok_or_else(|| {
            AiError::InvalidConfiguration("capability definitions are too large".to_owned())
        })?;
    }
    Ok(total)
}

/// Selects the delivery mode and builds the exact initial surface in one step.
///
/// This is the single per-turn entry point: it measures the already-filtered
/// exact definitions, calls [`select_capability_delivery_mode`], then
/// [`prepare_capability_delivery_surface`]. Prompt text never reaches either
/// decision.
///
/// # Errors
///
/// Returns a safe error when no provider-declared mode can represent the
/// surface, the limits are invalid, or a definition is malformed.
pub fn plan_capability_delivery(
    provider: &ProviderCapabilities,
    index_fingerprint: &str,
    filtered_exact_definitions: Vec<ModelToolDefinition>,
    retained_definitions_frozen: bool,
    limits: AiCapabilityDeliveryLimits,
) -> Result<AiCapabilityDeliverySurface, AiError> {
    let bytes = capability_definition_bytes(&filtered_exact_definitions)?;
    let decision = select_capability_delivery_mode(
        provider,
        filtered_exact_definitions.len(),
        bytes,
        retained_definitions_frozen,
        limits,
    )?;
    prepare_capability_delivery_surface(decision, index_fingerprint, filtered_exact_definitions)
}
