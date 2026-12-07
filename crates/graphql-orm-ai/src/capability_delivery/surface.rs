//! Capability delivery mode selection, initial surface preparation, and offering plan freeze guards.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;

use crate::{AiError, ModelToolDefinition, ProviderCapabilities};

#[cfg(doc)]
use super::AiCapabilityDeliveryTurn;
use super::binding::{AiLoadedCapabilityBinding, hash_json};
use super::limits::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_DESCRIBE_TOOL_ID,
    AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID,
    AI_CAPABILITY_EXECUTE_TOOL_ID, AiCapabilityDeliveryDecision, AiCapabilityDeliveryLimits,
    AiCapabilityDeliveryMode, capability_definition_bytes,
};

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
    /// [`AiCapabilityDeliveryTurn::current_surface`] also retains the exact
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

/// `index_fingerprint` is `Some` only for client-deferred delivery, whose
/// installed definitions are catalogue-derived. The fixed broker passes `None`:
/// its three definitions depend on the broker protocol version alone, so a
/// catalogue change never alters the retained provider surface.
pub(super) fn discovery_definition(index_fingerprint: Option<&str>) -> ModelToolDefinition {
    broker_definition(
        AI_CAPABILITY_DISCOVER_TOOL_ID,
        "graphql_capabilities_discover",
        "Search the current reviewed GraphQL read-query capability index.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": 1024},
                "namespace": {"type": ["string", "null"], "maxLength": 256},
                "kind": {"type": ["string", "null"], "enum": ["generated_query", null]},
                "entityOrClass": {"type": ["string", "null"], "maxLength": 256},
                "maximumResults": {"type": "integer", "minimum": 1, "maximum": 32}
            },
            "required": ["text", "maximumResults"],
            "additionalProperties": false
        }),
    )
}

fn fixed_discovery_definition() -> ModelToolDefinition {
    broker_definition(
        AI_CAPABILITY_DISCOVER_TOOL_ID,
        "graphql_capabilities_discover",
        "Search the current reviewed read capabilities. A generated_entity candidate covers every read operation of one entity; its operations list names them.",
        None,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": 1024},
                "namespace": {"type": ["string", "null"], "maxLength": 256},
                "kind": {
                    "type": ["string", "null"],
                    "enum": ["generated_query", "generated_entity", "reviewed_static", null],
                    "description": "generated_query: every generated read; generated_entity: entity capabilities only; reviewed_static: reviewed tools only."
                },
                "entityOrClass": {"type": ["string", "null"], "maxLength": 256},
                "maximumResults": {"type": "integer", "minimum": 1, "maximum": 32}
            },
            "required": ["text", "maximumResults"],
            "additionalProperties": false
        }),
    )
}

pub(super) fn fixed_broker_definitions() -> Vec<ModelToolDefinition> {
    let index_fingerprint = None;
    let discover = fixed_discovery_definition();
    let describe = broker_definition(
        AI_CAPABILITY_DESCRIBE_TOOL_ID,
        "graphql_capabilities_describe",
        "Load one exact current capability. Returns a loadedReference and one compact typed signature per operation; expand any named type with graphql_capabilities_describe_type.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "capabilityId": {"type": "string", "maxLength": 200},
                "candidateFingerprint": {"type": "string", "minLength": 64, "maxLength": 64}
            },
            "required": ["capabilityId", "candidateFingerprint"],
            "additionalProperties": false
        }),
    );
    let describe_type = broker_definition(
        AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
        "graphql_capabilities_describe_type",
        "Expand one named type of a loaded capability's signature: an input type from inputTypes, select, or select.<relationship path>. Long types are paged with offset.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "loadedReference": {
                    "type": "string", "minLength": 64, "maxLength": 64,
                    "description": "Exact loadedReference returned by the matching describe call."
                },
                "operation": {
                    "type": ["string", "null"], "minLength": 1, "maxLength": 256,
                    "description": "Operation of an entity capability, from its describe result. Omit for a capability with one operation."
                },
                "type": {"type": "string", "minLength": 1, "maxLength": 512},
                "offset": {"type": ["integer", "null"], "minimum": 0, "maximum": 1000000},
                "limit": {"type": ["integer", "null"], "minimum": 1, "maximum": 128}
            },
            "required": ["loadedReference", "type"],
            "additionalProperties": false
        }),
    );
    let execute = broker_definition(
        AI_CAPABILITY_EXECUTE_TOOL_ID,
        "graphql_capabilities_execute",
        "Execute one operation of a previously loaded exact capability. Use only argument and selection paths its signature and expanded types admit: flatten argument leaves into name/value entries with dotted paths, and omit optional fields you do not need.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "loadedReference": {
                    "type": "string", "minLength": 64, "maxLength": 64,
                    "description": "Exact loadedReference returned by the matching describe call."
                },
                "operation": {
                    "type": ["string", "null"], "minLength": 1, "maxLength": 256,
                    "description": "Operation of an entity capability, from its describe result. Omit for a capability with one operation."
                },
                "arguments": {
                    "type": "array", "maxItems": 64,
                    "description": "Optional root arguments of the signature. Flatten each supplied scalar leaf into one name/value entry using its dotted public path, for example where.status.eq; omit this array when no root argument is needed.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {
                                "type": "string", "minLength": 1, "maxLength": 256,
                                "description": "Exact dotted public argument path admitted by the signature."
                            },
                            "value": {
                                "type": ["string", "integer", "number", "boolean", "null"],
                                "description": "Scalar value for the exact argument path."
                            }
                        },
                        "required": ["name", "value"],
                        "additionalProperties": false
                    }
                },
                "selections": {
                    "type": "array", "maxItems": 256, "uniqueItems": true,
                    "description": "One or more exact dotted scalar paths from the select type and its select.<path> expansions.",
                    "items": {"type": "string", "maxLength": 512}
                },
                "relationshipArguments": {
                    "type": "array", "maxItems": 64,
                    "description": "Optional arguments of a selected relationship path, as listed by its select type. Omit when none applies.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "minLength": 1, "maxLength": 512},
                            "arguments": {
                                "type": "array", "maxItems": 64,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "name": {"type": "string", "minLength": 1, "maxLength": 256},
                                        "value": {"type": ["string", "integer", "number", "boolean", "null"]}
                                    },
                                    "required": ["name", "value"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "required": ["path", "arguments"],
                        "additionalProperties": false
                    }
                },
                "relationshipMaximumItems": {
                    "type": "array", "maxItems": 64,
                    "description": "Optional bounds of selected relationship paths whose select type lists maximumItems. Omit otherwise.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "minLength": 1, "maxLength": 512},
                            "maximumItems": {"type": "integer", "minimum": 1, "maximum": 10000}
                        },
                        "required": ["path", "maximumItems"],
                        "additionalProperties": false
                    }
                },
                "maximumItems": {
                    "type": ["integer", "null"], "minimum": 1, "maximum": 10000,
                    "description": "Root result bound. Supply a positive value when the operation lists maximumItems; otherwise omit it."
                }
            },
            "required": ["loadedReference", "selections"],
            "additionalProperties": false
        }),
    );
    vec![discover, describe, describe_type, execute]
}

fn broker_definition(
    tool_id: &str,
    provider_name: &str,
    description: &str,
    index_fingerprint: Option<&str>,
    parameters: serde_json::Value,
) -> ModelToolDefinition {
    let fingerprint = match index_fingerprint {
        Some(index_fingerprint) => hash_json(&json!({
            "version": 1,
            "tool_id": tool_id,
            "index_fingerprint": index_fingerprint,
            "parameters": parameters.clone(),
        })),
        None => hash_json(&json!({
            "version": 2,
            "tool_id": tool_id,
            "broker_version": AI_CAPABILITY_BROKER_VERSION,
            "parameters": parameters.clone(),
        })),
    };
    ModelToolDefinition {
        tool_id: tool_id.to_owned(),
        provider_name: provider_name.to_owned(),
        fingerprint,
        description: description.to_owned(),
        parameters,
        strict: true,
        defer_loading: false,
    }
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

/// Returns the four frozen fixed-broker definitions: discover, describe,
/// describe-type and execute.
///
/// The definitions are crate-authored and deterministic: a host installs them
/// verbatim and cannot widen, rename, or re-fingerprint the broker surface.
/// They depend only on [`AI_CAPABILITY_BROKER_VERSION`] and never on a
/// catalogue or schema fingerprint, so they are identical before and after any
/// catalogue change.
pub fn capability_broker_definitions() -> Vec<ModelToolDefinition> {
    fixed_broker_definitions()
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
