//! Provider-neutral capability delivery, loading, and run fencing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use agql_auth::{Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use futures::StreamExt;
use graphql_orm_ai_tool_profiles::AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    AiApprovalRule, AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet,
    AiCapabilityIndexSetSearchResult, AiCapabilityKind, AiCapabilityRankedMatch,
    AiCapabilitySearchQuery, AiError, AiGraphqlQueryCapability, AiRunId, AiSessionId,
    AiSharedTypePlanSchema, AiToolCatalog, AiToolId, AiToolRisk, DataClassification,
    GraphqlExecutionTargetId, GraphqlExecutionTargetRegistry, ModelReasoningEffort,
    ModelToolDefinition, ProviderCapabilities, ProviderKind,
};

/// Frozen broker tool identifier for bounded capability discovery.
pub const AI_CAPABILITY_DISCOVER_TOOL_ID: &str = "graphql.capabilities.discover";
/// Frozen broker tool identifier for loading one exact capability contract.
pub const AI_CAPABILITY_DESCRIBE_TOOL_ID: &str = "graphql.capabilities.describe";
/// Frozen broker tool identifier for executing one loaded exact capability.
pub const AI_CAPABILITY_EXECUTE_TOOL_ID: &str = "graphql.capabilities.execute";
/// Frozen broker tool identifier for expanding one named type of a loaded
/// capability's signature (broker version 2).
pub const AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID: &str = "graphql.capabilities.describe_type";
/// Frozen broker tool identifier for browsing the current capabilities by
/// hierarchy: namespace, capability, operation (broker version 3).
pub const AI_CAPABILITY_BROWSE_TOOL_ID: &str = "graphql.capabilities.browse";

/// Current broker protocol version.
///
/// Version 2 adds the `describe_type` operation, returns compact typed
/// signatures from `describe` instead of the plan schema, discovers one
/// entity capability per entity, and takes the entity's `operation` at
/// `describe_type` and `execute`. Version 3 adds the `browse` operation and
/// continuation handles on `execute`. The version is hashed into the fixed
/// broker definitions and every fixed-broker session binding, so a session
/// bound under an earlier version rebinds once.
pub const AI_CAPABILITY_BROKER_VERSION: u16 = 3;

/// Most continuation handles one broker session retains. The oldest handle
/// is dropped first; a dropped handle is a stale selection.
pub const AI_CAPABILITY_MAXIMUM_CONTINUATIONS: usize = 32;

/// Most executions one continuation chain admits, including its first page.
///
/// The budget is shared by every handle of the chain: reusing a handle or
/// redeeming handles concurrently draws on it too, so this bounds the total
/// work of a chain, not only its depth. Once it is spent, no new handle is
/// issued and every retained handle of the chain is a stale selection.
pub const AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES: u16 = 256;

/// Response version of client-deferred discovery, whose contract broker
/// version 3 leaves unchanged.
pub const AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION: u16 = 2;

/// Largest page of one `browse` call, and its default.
pub const AI_CAPABILITY_BROWSE_PAGE_MAXIMUM: u16 = 32;

/// Most policy decisions discover or browse sends to
/// [`AiCapabilityAuthorityPolicy::authorize_discovery`] in one call.
/// A host's [`AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`]
/// lowers it. An entity with more grouped roots is decided alone, split
/// across calls, and admitted only once every part is decided.
pub const AI_CAPABILITY_BROWSE_POLICY_BATCH: usize = 256;

/// Largest `browse` offset: the most entries an index set can hold, so every
/// `nextOffset` a browse returns is an accepted offset.
pub const AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET: u32 = 1_048_576;

/// Maximum reviewed static tools one run may reach through the fixed broker.
///
/// Brokered static tools are not provider definitions, so this bound is
/// independent of the 128 exact static bootstrap fingerprints a retained
/// provider session admits.
pub const AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS: usize = 8_192;

/// Capability-definition delivery strategy selected by the coordinator.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCapabilityDeliveryMode {
    /// Send a small exact definition set eagerly.
    EagerExact,
    /// Start with discovery and install selected definitions on continuation.
    ClientDeferred,
    /// Use a reviewed provider-native search/deferred-loading representation.
    ProviderDeferred,
    /// Keep a frozen discovery/describe/execute broker for the full session.
    FixedBroker,
}

/// Deployment bounds used when selecting a capability delivery strategy.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiCapabilityDeliveryLimits {
    /// Prefer the fixed broker over provider-native deferred loading when the
    /// exact definitions exceed the eager limits. On by default; set `false`
    /// (or call [`Self::with_provider_deferred_for_large_surfaces`]) to keep
    /// `ProviderDeferred` for large surfaces.
    #[serde(
        default = "default_prefer_fixed_broker_for_large_surfaces",
        skip_serializing_if = "is_true"
    )]
    pub prefer_fixed_broker_for_large_surfaces: bool,
    /// Maximum definitions admitted into eager mode.
    pub maximum_eager_definitions: u16,
    /// Maximum canonical definition bytes admitted into eager mode.
    pub maximum_eager_definition_bytes: u32,
    /// Maximum exact definitions installed after one discovery continuation.
    pub maximum_deferred_definitions: u16,
    /// Maximum bounded discovery results retained per fenced run.
    #[serde(default = "default_maximum_retained_searches")]
    pub maximum_retained_searches: u16,
    /// Maximum short-lived loaded bindings retained per fenced run.
    #[serde(default = "default_maximum_loaded_bindings")]
    pub maximum_loaded_bindings: u16,
    /// Maximum serialized bytes of one discovery, browse, describe, or type page.
    /// Application-tool dispatch also applies the host's output byte limit.
    #[serde(default = "default_maximum_describe_bytes")]
    pub maximum_describe_bytes: u32,
}

// Serde's `skip_serializing_if` passes the field by reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(value: &bool) -> bool {
    *value
}

const fn default_prefer_fixed_broker_for_large_surfaces() -> bool {
    true
}

const fn default_maximum_retained_searches() -> u16 {
    4
}

const fn default_maximum_loaded_bindings() -> u16 {
    16
}

const fn default_maximum_describe_bytes() -> u32 {
    512 * 1024
}

impl Default for AiCapabilityDeliveryLimits {
    fn default() -> Self {
        Self {
            prefer_fixed_broker_for_large_surfaces: default_prefer_fixed_broker_for_large_surfaces(
            ),
            maximum_eager_definitions: 16,
            maximum_eager_definition_bytes: 256 * 1024,
            maximum_deferred_definitions: 8,
            maximum_retained_searches: default_maximum_retained_searches(),
            maximum_loaded_bindings: default_maximum_loaded_bindings(),
            maximum_describe_bytes: default_maximum_describe_bytes(),
        }
    }
}

impl AiCapabilityDeliveryLimits {
    /// Opts out of the fixed-broker preference: a provider that supports
    /// `ProviderDeferred` keeps native deferred loading above the eager
    /// limits, as before broker version 2.
    ///
    /// The selected mode is part of the retained session binding, so
    /// changing this setting rebinds retained sessions.
    #[must_use]
    pub const fn with_provider_deferred_for_large_surfaces(mut self) -> Self {
        self.prefer_fixed_broker_for_large_surfaces = false;
        self
    }

    /// Rejects a limit set that cannot represent a complete
    /// discover/describe/describe-type/execute broker interaction.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any bound is zero or a
    /// broker bound is outside its compiled ceiling.
    pub fn validate(self) -> Result<(), AiError> {
        if self.maximum_eager_definitions == 0
            || self.maximum_eager_definition_bytes == 0
            || self.maximum_deferred_definitions == 0
            || self.maximum_deferred_definitions > self.maximum_loaded_bindings
            || self.maximum_retained_searches == 0
            || self.maximum_retained_searches > 64
            || self.maximum_loaded_bindings == 0
            || self.maximum_loaded_bindings > 256
            || self.maximum_describe_bytes < 1_024
            || self.maximum_describe_bytes > 4 * 1_024 * 1_024
        {
            return Err(AiError::InvalidConfiguration(
                "capability delivery limits are invalid".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Coordinator-selected exact capability delivery decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AiCapabilityDeliveryDecision {
    mode: AiCapabilityDeliveryMode,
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
    mode: AiCapabilityDeliveryMode,
    tools: Vec<ModelToolDefinition>,
    offering: Option<AiCapabilityOfferingSnapshot>,
}

#[derive(Debug)]
struct AiCapabilityOfferingState {
    tools: Vec<ModelToolDefinition>,
    static_fingerprints: BTreeSet<String>,
    generation: u64,
    frozen_plans: usize,
}

#[derive(Clone, Debug)]
struct AiCapabilityOfferingSnapshot {
    state: Arc<Mutex<AiCapabilityOfferingState>>,
    generation: u64,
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
fn discovery_definition(index_fingerprint: Option<&str>) -> ModelToolDefinition {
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
        "Search the current reviewed capabilities. A generated_entity candidate covers every read operation of one entity; its operations list names them. A generated_mutation candidate is a change this run may request; describe reports whether it needs approval. A generated_subscription candidate waits for one matching event. Describe a candidate with its capabilityId and candidateReference.",
        None,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": 1024},
                "namespace": {"type": ["string", "null"], "maxLength": 256},
                "kind": {
                    "type": ["string", "null"],
                    "enum": ["generated_query", "generated_entity", "reviewed_static", "generated_mutation", "generated_subscription", null],
                    "description": "generated_query: every generated read; generated_entity: entity capabilities only; reviewed_static: reviewed tools only; generated_mutation: generated mutations only; generated_subscription: generated event waits only."
                },
                "entityOrClass": {"type": ["string", "null"], "maxLength": 256},
                "maximumResults": {"type": "integer", "minimum": 1, "maximum": 32}
            },
            "required": ["text", "maximumResults"],
            "additionalProperties": false
        }),
    )
}

/// Fingerprint of the frozen fixed-broker execute definition of the current
/// broker version: the only provider-facing identity a broker-routed
/// tool-call row may carry.
pub(crate) fn fixed_broker_execute_fingerprint() -> &'static str {
    static FINGERPRINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FINGERPRINT.get_or_init(|| {
        fixed_broker_definitions()
            .into_iter()
            .find(|definition| definition.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
            .map(|definition| definition.fingerprint)
            .unwrap_or_default()
    })
}

fn fixed_broker_definitions() -> Vec<ModelToolDefinition> {
    let index_fingerprint = None;
    let discover = fixed_discovery_definition();
    let browse = broker_definition(
        AI_CAPABILITY_BROWSE_TOOL_ID,
        "graphql_capabilities_browse",
        "Browse the current reviewed capabilities by hierarchy when a search is ambiguous. level namespaces lists the logical namespaces; capabilities lists the capabilities of one namespace, optionally of one entity; operations lists the operations of one entity capability. Every listed capability can be described with its capabilityId and candidateReference. Page with offset and nextOffset.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "level": {"type": "string", "enum": ["namespaces", "capabilities", "operations"]},
                "namespace": {
                    "type": ["string", "null"], "maxLength": 256,
                    "description": "Namespace from level namespaces. Required for capabilities and operations."
                },
                "entity": {
                    "type": ["string", "null"], "maxLength": 256,
                    "description": "Entity name. Optional for capabilities; required for operations."
                },
                "offset": {"type": ["integer", "null"], "minimum": 0, "maximum": AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET},
                "limit": {"type": ["integer", "null"], "minimum": 1, "maximum": AI_CAPABILITY_BROWSE_PAGE_MAXIMUM}
            },
            "required": ["level"],
            "additionalProperties": false
        }),
    );
    let describe = broker_definition(
        AI_CAPABILITY_DESCRIBE_TOOL_ID,
        "graphql_capabilities_describe",
        "Load one exact current capability. Returns a loadedReference and one compact typed signature per operation; expand any named type with graphql_capabilities_describe_type.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "capabilityId": {"type": "string", "maxLength": 200},
                "candidateReference": {
                    "type": "string", "minLength": 64, "maxLength": 64,
                    "description": "Exact candidateReference of a discover or browse candidate returned in this run."
                }
            },
            "required": ["capabilityId", "candidateReference"],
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
        "Execute one operation of a previously loaded exact capability. Use only argument and selection paths its signature and expanded types admit: flatten argument leaves into name/value entries with dotted paths, and omit optional fields you do not need. When a result carries a continuation handle, fetch the next page with loadedReference, operation and continuation only. A mutation whose description requires approval is not run by this call: it waits for that approval. A subscription waits for one event: send observation within its described bounds, with an optional condition on a selected field.",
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
                    "type": "array", "maxItems": AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES,
                    "description": "Optional root arguments of the signature: one name/value entry per supplied scalar leaf, named by its dotted public path, for example where.status.eq.",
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
                    "description": "One or more exact dotted scalar paths from the select type and its select.<path> expansions. Required except with continuation, and empty for a capability with a fixed result.",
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
                                "type": "array", "maxItems": AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES,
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
                },
                "continuation": {
                    "type": ["string", "null"], "minLength": 64, "maxLength": 64,
                    "description": "Continuation handle from the previous page of this loadedReference and operation. With it, send no arguments, selections, relationship options or maximumItems: the server repeats the same query for the next page."
                },
                "observation": {
                    "type": "object",
                    "properties": {
                        "timeoutSeconds": {"type": "integer", "minimum": 1},
                        "maximumEvents": {"type": "integer", "minimum": 1},
                        "condition": {
                            "type": "object",
                            "properties": {
                                "field": {"type": "string"},
                                "operator": {"type": "string"},
                                "value": {"type": ["string", "integer", "number", "boolean", "null"]}
                            },
                            "required": ["field", "operator", "value"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["timeoutSeconds", "maximumEvents"],
                    "additionalProperties": false
                }
            },
            "required": ["loadedReference"],
            "additionalProperties": false
        }),
    );
    vec![discover, browse, describe, describe_type, execute]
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

/// Execution-relevant retained provider-session definition binding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiProviderCapabilitySessionBinding {
    /// Selected delivery mode.
    delivery_mode: AiCapabilityDeliveryMode,
    /// Canonical capability-index-set fingerprint for catalogue-derived
    /// modes; `None` for the fixed broker.
    capability_index_fingerprint: Option<String>,
    /// Stable fingerprints of frozen static bootstrap tools.
    static_bootstrap_tool_fingerprints: BTreeSet<String>,
    /// Reviewed provider projection algorithm version.
    provider_projection_version: String,
    /// Exact model.
    model: String,
    /// Exact reasoning effort, including `Unspecified`.
    reasoning_effort: ModelReasoningEffort,
    /// Persisted provider registration identity.
    registration_identity: String,
    /// Complete session-definition fingerprint.
    fingerprint: String,
}

impl AiProviderCapabilitySessionBinding {
    /// Creates one immutable provider-session binding.
    ///
    /// `EagerExact`, `ProviderDeferred` and `ClientDeferred` definitions are
    /// derived from the catalogue, so their binding includes
    /// `capability_index_fingerprint` and rotates when the catalogue changes.
    ///
    /// A `FixedBroker` binding covers the broker protocol version
    /// ([`AI_CAPABILITY_BROKER_VERSION`]), the static bootstrap surface, the
    /// delivery mode and the provider identity only. The supplied index
    /// fingerprint is validated and then dropped: it is neither stored nor
    /// hashed, so a schema or catalogue change keeps the retained session.
    /// Describe and execute remain authoritative: each revalidates the current
    /// index, schema, entry and policy fingerprints and refuses a drifted
    /// selection with the recoverable [`AI_CAPABILITY_STALE`] outcome.
    ///
    /// # Errors
    ///
    /// Rejects missing, unbounded, or control-character-bearing values and more
    /// than 128 static bootstrap fingerprints. Provider-specific definition and
    /// byte limits still apply independently to the complete projected surface.
    pub fn new(
        delivery_mode: AiCapabilityDeliveryMode,
        capability_index_fingerprint: impl Into<String>,
        static_bootstrap_tool_fingerprints: BTreeSet<String>,
        provider_projection_version: impl Into<String>,
        model: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        registration_identity: impl Into<String>,
    ) -> Result<Self, AiError> {
        let capability_index_fingerprint = capability_index_fingerprint.into();
        let provider_projection_version = provider_projection_version.into();
        let model = model.into();
        let registration_identity = registration_identity.into();
        for value in [provider_projection_version.as_str(), model.as_str()] {
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
                return Err(AiError::InvalidConfiguration(
                    "provider capability session binding is invalid".to_owned(),
                ));
            }
        }
        if !crate::valid_sha256(&capability_index_fingerprint)
            || !crate::valid_sha256(&registration_identity)
            || static_bootstrap_tool_fingerprints.len() > 128
            || static_bootstrap_tool_fingerprints
                .iter()
                .any(|value| !crate::valid_sha256(value))
        {
            return Err(AiError::InvalidConfiguration(
                "provider bootstrap tool binding is invalid".to_owned(),
            ));
        }
        let (capability_index_fingerprint, fingerprint) =
            if delivery_mode == AiCapabilityDeliveryMode::FixedBroker {
                let fingerprint = hash_json(&json!({
                    "version": 2,
                    "delivery_mode": delivery_mode,
                    "broker_version": AI_CAPABILITY_BROKER_VERSION,
                    "static_bootstrap_tool_fingerprints": static_bootstrap_tool_fingerprints,
                    "provider_projection_version": provider_projection_version,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                    "registration_identity": registration_identity,
                }));
                (None, fingerprint)
            } else {
                let fingerprint = hash_json(&json!({
                    "version": 1,
                    "delivery_mode": delivery_mode,
                    "capability_index_fingerprint": capability_index_fingerprint,
                    "static_bootstrap_tool_fingerprints": static_bootstrap_tool_fingerprints,
                    "provider_projection_version": provider_projection_version,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                    "registration_identity": registration_identity,
                }));
                (Some(capability_index_fingerprint), fingerprint)
            };
        Ok(Self {
            delivery_mode,
            capability_index_fingerprint,
            static_bootstrap_tool_fingerprints,
            provider_projection_version,
            model,
            reasoning_effort,
            registration_identity,
            fingerprint,
        })
    }

    /// Coordinator-selected delivery mode.
    pub const fn delivery_mode(&self) -> AiCapabilityDeliveryMode {
        self.delivery_mode
    }

    /// Exact canonical capability-index-set fingerprint bound into a
    /// catalogue-derived delivery mode.
    ///
    /// Returns `None` for [`AiCapabilityDeliveryMode::FixedBroker`], whose
    /// binding does not depend on the catalogue.
    pub fn capability_index_fingerprint(&self) -> Option<&str> {
        self.capability_index_fingerprint.as_deref()
    }

    /// Exact canonical capability-index-set fingerprint.
    ///
    /// This is the explicit multi-target name for
    /// [`Self::capability_index_fingerprint`].
    pub fn capability_index_set_fingerprint(&self) -> Option<&str> {
        self.capability_index_fingerprint.as_deref()
    }

    /// Exact frozen static bootstrap tool fingerprints.
    pub fn static_bootstrap_tool_fingerprints(&self) -> &BTreeSet<String> {
        &self.static_bootstrap_tool_fingerprints
    }

    /// Reviewed provider projection algorithm version.
    pub fn provider_projection_version(&self) -> &str {
        &self.provider_projection_version
    }

    /// Exact model bound into the retained session.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Exact reasoning effort bound into the retained session.
    pub const fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.reasoning_effort
    }

    /// Immutable provider registration identity incorporated into this binding.
    pub fn registration_identity(&self) -> &str {
        &self.registration_identity
    }

    /// Complete immutable binding fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

/// Exact run fence supplied when loading or executing one discovered entry.
#[derive(Clone, Debug)]
pub struct AiCapabilityRunBinding {
    /// Session identifier.
    pub session_id: AiSessionId,
    /// Run identifier.
    pub run_id: AiRunId,
    /// Exact attempt identifier.
    pub attempt_id: Uuid,
    /// Monotonic lease generation.
    pub lease_generation: i64,
    /// Provider family.
    pub provider_kind: ProviderKind,
    /// Exact provider capability-session fingerprint.
    pub provider_session_fingerprint: String,
}

/// Current host authorization decision for loading/executing one entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityAuthorityDecision {
    /// Whether the current principal may use the exact entry in this run.
    pub allowed: bool,
    /// Safe current policy fingerprint/version bound into the handle.
    pub policy_fingerprint: String,
}

/// Number of per-entry [`AiCapabilityAuthorityPolicy::authorize`] calls the
/// default [`AiCapabilityAuthorityPolicy::authorize_discovery`] keeps in flight.
pub const AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY: usize = 16;

/// Stable [`AiError::InvalidInput`] message returned when one discovery query
/// matches more entries than the broker's configured
/// [`AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`].
///
/// The model should narrow the query. The refusal depends only on how many
/// entries match, permitted or not, and is decided before any policy call.
pub const AI_CAPABILITY_DISCOVERY_TOO_BROAD: &str =
    "capability discovery query matches too many capabilities; narrow the query";

pub(crate) const DISCOVERY_BYTES_EXCEEDED: &str =
    "capability discovery response exceeds its byte limit";
pub(crate) const BROWSE_BYTES_EXCEEDED: &str = "capability browse page exceeds its byte limit";
pub(crate) const DESCRIBE_BYTES_EXCEEDED: &str = "capability description exceeds its byte limit";
pub(crate) const DESCRIPTION_SIGNATURES_BYTES_EXCEEDED: &str =
    "capability planning contract exceeds its deployment bound";
pub(crate) const TYPE_PAGE_BYTES_EXCEEDED: &str =
    "broker capability type page exceeds its bound; request a smaller limit";

pub(crate) fn bound_metadata(
    value: &serde_json::Value,
    limit: usize,
    error: &str,
) -> Result<(), AiError> {
    if serde_json::to_vec(value).is_ok_and(|encoded| encoded.len() <= limit) {
        Ok(())
    } else {
        Err(AiError::InvalidInput(error.to_owned()))
    }
}

/// Current host discovery decision bound to the exact ranked entry it decides.
///
/// The broker refuses a batch unless decision `i` names the capability of
/// ranked match `i`, so a host cannot attach one entry's decision to another.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityDiscoveryDecision {
    /// Exact capability this decision applies to.
    pub capability_id: AiToolId,
    /// Whether the current principal may see and load the capability.
    pub allowed: bool,
}

impl AiCapabilityDiscoveryDecision {
    /// Binds one decision to the exact ranked match it decides.
    pub fn for_match(candidate: &AiCapabilityRankedMatch<'_>, allowed: bool) -> Self {
        Self {
            capability_id: candidate.entry().id.clone(),
            allowed,
        }
    }
}

/// Fresh host policy applied after principal rehydration for every load and
/// again for every execution.
///
/// A denial is `Ok` with `allowed: false`. Return `Err` only when policy
/// cannot be evaluated, for example an unavailable store. Discovery fails the
/// whole search on any `Err`, so returning `Err(Forbidden)` for an entry the
/// principal may not see turns search success into a signal that a hidden
/// entry matched the query.
#[async_trait]
pub trait AiCapabilityAuthorityPolicy: Send + Sync {
    /// Applies current scope, classification, capability-kind, provider,
    /// session, and target policy.
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        owning_index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
        run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError>;

    /// Applies current policy to every ranked discovery match of one search.
    ///
    /// The broker passes every entry that matches the query, in rank order and
    /// before the query's result ceiling, and truncates only after this
    /// returns. Each [`AiCapabilityKind::GeneratedEntity`] match is followed
    /// by the [`AiCapabilityKind::GeneratedQuery`] entries of the roots it
    /// groups; the broker returns the entity only with the roots this batch
    /// admits, lists only those roots, and ranks it on its own metadata and
    /// those roots alone. In per-root (client-deferred) discovery, the entity
    /// entry of a grouped root precedes that root's first match, and the root
    /// is returned only when both are admitted. A restricted principal therefore receives its permitted
    /// candidates even when unpermitted entries rank above them. When every
    /// policy call succeeds, the amount of policy work depends on the query
    /// and catalogue, never on which candidates the principal may use.
    ///
    /// One search can therefore evaluate up to the index set's
    /// `maximum_entries` matches (16,384 by default), plus the grouped roots
    /// of each matching entity. Bound it with
    /// [`AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`].
    ///
    /// The result must hold exactly one decision per match, in the same order,
    /// and decision `i` must carry the `capability_id` of `matches[i]`; build
    /// each with [`AiCapabilityDiscoveryDecision::for_match`]. The broker
    /// refuses a missing, extra, duplicated or reordered decision with
    /// [`AiError::Forbidden`] and returns no candidates.
    ///
    /// The default calls [`Self::authorize`] for each match, keeping up to
    /// [`AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY`] calls in flight on
    /// the calling task, and stops at the first error. Override it to decide
    /// the batch from one current lookup. An override must apply the same
    /// current decision [`Self::authorize`] would and must not cache an
    /// authority decision across searches.
    ///
    /// # Errors
    ///
    /// Returns the first policy failure. A denial is not a failure: report it
    /// as `allowed: false`, because any `Err` fails the whole search and so
    /// reveals that the failing entry matched.
    async fn authorize_discovery(
        &self,
        principal: &ResolvedPrincipal,
        matches: &[AiCapabilityRankedMatch<'_>],
        run: &AiCapabilityRunBinding,
    ) -> Result<Vec<AiCapabilityDiscoveryDecision>, AiError> {
        let mut pending = futures::stream::FuturesOrdered::new();
        let mut remaining = matches.iter();
        let mut decisions = Vec::with_capacity(matches.len());
        loop {
            while pending.len() < AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY {
                let Some(candidate) = remaining.next() else {
                    break;
                };
                pending.push_back(self.authorize(
                    principal,
                    candidate.index(),
                    candidate.entry(),
                    run,
                ));
            }
            let Some(decision) = pending.next().await else {
                break;
            };
            let candidate = &matches[decisions.len()];
            decisions.push(AiCapabilityDiscoveryDecision::for_match(
                candidate,
                decision?.allowed,
            ));
        }
        Ok(decisions)
    }
}

/// Supplies the current exact index. Implementations may cache immutable
/// catalogue data but must never cache an authority decision.
pub trait AiCurrentCapabilityIndex: Send + Sync {
    /// Returns the current complete index for one logical run target.
    fn current_index(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndex>, AiError>;
}

/// A host-owned, monotonically increasing version of everything that can
/// revoke a brokered capability: host capability policy and the broker's
/// current index.
///
/// Publish each revoking policy or index change together with a strictly
/// larger version, for example by updating both under the same lock. If
/// publication spans separate writes, return `None` throughout the update,
/// then publish a larger version once the new state is visible. Readers of
/// policy and index must observe updates in the same order as this version.
/// Never reuse a version.
///
/// Reads are synchronous. Admission still checks current policy and index
/// for each wait. See
/// [`crate::OrmAiSubscriptionWaitService::admit_subscription_results`].
pub trait AiCapabilityRevocationVersion: Send + Sync {
    /// The stable current version, or `None` while a change is in progress.
    fn current_version(&self) -> Option<u64>;
}

/// Supplies the current canonical set of independently compiled indexes.
///
/// Implementations may cache immutable catalogue data but must never cache an
/// authority decision. Every capability ID in the returned set has one exact
/// owning logical target. A single-index source automatically implements this
/// contract for backward-compatible consumers.
pub trait AiCurrentCapabilityIndexSet: Send + Sync {
    /// Returns the complete current multi-target index set for one run.
    fn current_index_set(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError>;
}

impl<T> AiCurrentCapabilityIndexSet for T
where
    T: AiCurrentCapabilityIndex + ?Sized,
{
    fn current_index_set(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError> {
        let index = self.current_index(run)?;
        Ok(Arc::new(AiCapabilityIndexSet::compile([index])?))
    }
}

/// Opaque short-lived crate-owned loaded capability proof.
///
/// Fields are private and the type is not deserializable, so a host or model
/// cannot construct fingerprints, substitute a target, or change a run fence.
#[derive(Clone, Debug)]
pub struct AiLoadedCapabilityBinding {
    nonce: Uuid,
    /// The model-facing `loadedReference`, fixed at load and kept when a
    /// hidden-only catalogue change refreshes the binding.
    reference: String,
    /// [`visible_fingerprint`] of the capability as this principal was shown
    /// it at load.
    visible_fingerprint: String,
    principal_reference_fingerprint: String,
    capability_id: AiToolId,
    capability_kind: AiCapabilityKind,
    capability_fingerprint: String,
    /// The entry's reviewed approval rule at load. A session decides from it
    /// whether its bound rules reach a loaded generated mutation before any
    /// other check, so a refused mutation is an unknown reference to it.
    approval: AiApprovalRule,
    entry_fingerprint: String,
    index_set_fingerprint: String,
    index_fingerprint: String,
    schema_fingerprint: String,
    semantic_catalogue_fingerprint: String,
    target_policy_fingerprint: String,
    policy_fingerprint: String,
    session_id: AiSessionId,
    run_id: AiRunId,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_kind: ProviderKind,
    provider_session_fingerprint: String,
    expires_at: OffsetDateTime,
    /// Operations of an entity capability current host policy admitted at
    /// load, in operation-name order. Empty for every other kind.
    operations: Vec<AiLoadedCapabilityOperation>,
    /// Keep only the advertised roots when refreshing an inline description.
    described_roots_only: bool,
    /// For a root an entity capability groups, the host-policy fingerprint
    /// of the entity entry, which is decided at load and again at execute.
    entity_policy_fingerprint: Option<String>,
}

/// One operation of a loaded entity capability, as admitted at load.
#[derive(Clone, Debug)]
struct AiLoadedCapabilityOperation {
    operation_name: String,
    capability_id: AiToolId,
    capability_fingerprint: String,
}

struct LoadedOperationSnapshot {
    indexes: Arc<AiCapabilityIndexSet>,
    loaded: AiLoadedCapabilityBinding,
}

/// The exact executable root a broker call resolved from a loaded binding.
struct LoadedTarget {
    capability_id: AiToolId,
    capability_kind: AiCapabilityKind,
    capability_fingerprint: String,
    /// Model-facing contract of the resolved root, which a continued page
    /// must share with its first page.
    contract_fingerprint: String,
    operation_name: String,
}

impl AiLoadedCapabilityBinding {
    /// Operations of a loaded entity capability that current host policy
    /// admitted at load, in operation-name order. Empty for every other kind.
    pub fn operation_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.operations
            .iter()
            .map(|operation| operation.operation_name.as_str())
    }

    /// Stable capability ID carried to the ordinary durable tool broker.
    pub fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Exact loaded capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Opaque non-authoritative audit reference.
    pub fn audit_reference(&self) -> String {
        self.reference.clone()
    }
}

#[derive(Clone)]
struct CachedCapabilityDiscovery {
    /// The issued search, with the fence of the run its references were
    /// issued to. A cached search answers only that principal, session,
    /// run, attempt and provider session.
    issued: IssuedSearch,
    expires_at: OffsetDateTime,
}

#[derive(Clone)]
struct CapabilityDiscoveryCache {
    entries: Arc<Mutex<VecDeque<CachedCapabilityDiscovery>>>,
    ttl: Duration,
    maximum_searches: usize,
}

/// Snapshot of registered capability-to-target mappings from an
/// [`AiToolCatalog`], used by [`AiCapabilityDiscoveryBroker`] as defence in
/// depth to ensure every entry and grouped operation in a capability index
/// belongs to that index's declared logical target.
#[derive(Clone, Debug, Default)]
pub(crate) struct ActiveCapabilityTargets {
    query: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
    mutation: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
    subscription: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
    static_graphql: BTreeMap<AiToolId, GraphqlExecutionTargetId>,
}

impl ActiveCapabilityTargets {
    pub(crate) fn from_catalog(catalog: &AiToolCatalog) -> Self {
        let mut query = BTreeMap::new();
        for capability in catalog.query_capabilities() {
            query.insert(capability.id().clone(), capability.target_id().clone());
        }
        let mut mutation = BTreeMap::new();
        for capability in catalog.mutation_capabilities() {
            mutation.insert(capability.id().clone(), capability.target_id().clone());
        }
        let mut subscription = BTreeMap::new();
        for capability in catalog.subscription_capabilities() {
            subscription.insert(capability.id().clone(), capability.target_id().clone());
        }
        let mut static_graphql = BTreeMap::new();
        for descriptor in catalog.descriptors() {
            if let Some(contract) = &descriptor.graphql_contract {
                static_graphql.insert(descriptor.id.clone(), contract.target_id.clone());
            }
        }
        Self {
            query,
            mutation,
            subscription,
            static_graphql,
        }
    }

    fn matches_capability(
        &self,
        id: &AiToolId,
        expected_target: &GraphqlExecutionTargetId,
    ) -> bool {
        [
            &self.query,
            &self.mutation,
            &self.subscription,
            &self.static_graphql,
        ]
        .into_iter()
        .all(|map| map.get(id).is_none_or(|target| target == expected_target))
    }

    pub(crate) fn matches_index(&self, index: &AiCapabilityIndex) -> bool {
        let expected_target = index.target_id();
        index.entries().all(|entry| {
            self.matches_capability(&entry.id, expected_target)
                && entry
                    .operations
                    .iter()
                    .all(|member| self.matches_capability(&member.capability_id, expected_target))
        })
    }
}

/// Discovery and loaded-capability broker with fresh authority checks.
#[derive(Clone)]
pub struct AiCapabilityDiscoveryBroker {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    current_indexes: Arc<dyn AiCurrentCapabilityIndexSet>,
    active_targets: Option<Arc<GraphqlExecutionTargetRegistry>>,
    active_capability_targets: Option<Arc<ActiveCapabilityTargets>>,
    authority: Arc<dyn AiCapabilityAuthorityPolicy>,
    clock: Arc<dyn Clock>,
    loaded_ttl: Duration,
    discovery_cache: Option<CapabilityDiscoveryCache>,
    maximum_discovery_authorizations: Option<usize>,
    revocation_version: Option<Arc<dyn AiCapabilityRevocationVersion>>,
}

impl AiCapabilityDiscoveryBroker {
    /// Creates a broker with a bounded short-lived loaded handle TTL.
    ///
    /// # Errors
    ///
    /// Rejects TTLs outside one second through five minutes.
    pub fn new(
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        current_indexes: Arc<dyn AiCurrentCapabilityIndexSet>,
        authority: Arc<dyn AiCapabilityAuthorityPolicy>,
        clock: Arc<dyn Clock>,
        loaded_ttl: Duration,
    ) -> Result<Self, AiError> {
        if loaded_ttl < Duration::seconds(1) || loaded_ttl > Duration::minutes(5) {
            return Err(AiError::InvalidConfiguration(
                "loaded capability TTL is invalid".to_owned(),
            ));
        }
        Ok(Self {
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            current_indexes,
            active_targets: None,
            active_capability_targets: None,
            authority,
            clock,
            loaded_ttl,
            discovery_cache: None,
            maximum_discovery_authorizations: None,
            revocation_version: None,
        })
    }

    /// Binds the active logical-target schema pins checked before this broker
    /// serves discovery, browse, describe, type-expansion, or execution
    /// operations.
    ///
    /// When bound, every member index in the current index set must name a
    /// registered target whose active finished-SDL fingerprint matches the
    /// index; otherwise the broker fails closed with stale-capability
    /// rejection instead of serving metadata or admitting execution. This
    /// proves schema-pin consistency only and grants no execution authority.
    #[must_use]
    pub fn with_active_targets(mut self, targets: Arc<GraphqlExecutionTargetRegistry>) -> Self {
        self.active_targets = Some(targets);
        self
    }

    /// Binds the active [`AiToolCatalog`] capability-to-target mappings for
    /// defence-in-depth index validation.
    ///
    /// When bound, every entry and grouped entity operation in each member
    /// index that resolves to a registered capability in `catalog` must belong
    /// to that index's declared logical target; otherwise the broker fails
    /// closed with stale-capability rejection. This checks target consistency
    /// only and grants no execution authority.
    #[must_use]
    pub fn with_active_tool_catalog(mut self, catalog: &AiToolCatalog) -> Self {
        self.active_capability_targets =
            Some(Arc::new(ActiveCapabilityTargets::from_catalog(catalog)));
        self
    }

    pub(crate) fn with_active_capability_targets(
        mut self,
        targets: Arc<ActiveCapabilityTargets>,
    ) -> Self {
        self.active_capability_targets = Some(targets);
        self
    }

    pub(crate) fn has_active_targets(&self) -> bool {
        self.active_targets.is_some()
    }

    pub(crate) fn has_active_capability_targets(&self) -> bool {
        self.active_capability_targets.is_some()
    }

    fn current_index_set(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError> {
        let indexes = self.current_indexes.current_index_set(run)?;
        if let Some(targets) = &self.active_targets
            && !indexes
                .indexes()
                .all(|index| targets.matches_schema(index.target_id(), index.schema_fingerprint()))
        {
            return Err(stale_capability());
        }
        if let Some(capability_targets) = &self.active_capability_targets
            && !indexes
                .indexes()
                .all(|index| capability_targets.matches_index(index))
        {
            return Err(stale_capability());
        }
        Ok(indexes)
    }

    /// Supplies the host's revocation version of this broker's policy and
    /// index ([`AiCapabilityRevocationVersion`]).
    ///
    /// Required for brokered subscriptions: the durable-wait service refuses
    /// to register a broker-routed wait through a broker without it, and its
    /// final admission fails closed. Other broker operations do not use it.
    #[must_use]
    pub fn with_revocation_version(
        mut self,
        version: Arc<dyn AiCapabilityRevocationVersion>,
    ) -> Self {
        self.revocation_version = Some(version);
        self
    }

    pub(crate) fn has_revocation_version(&self) -> bool {
        self.revocation_version.is_some()
    }

    /// The host's current revocation version, when one is configured.
    pub(crate) fn revocation_version(&self) -> Option<u64> {
        self.revocation_version
            .as_ref()
            .and_then(|version| version.current_version())
    }

    /// The fingerprint of the current index set for `run`, read
    /// synchronously.
    pub(crate) fn current_index_set_fingerprint(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<String, AiError> {
        Ok(self.current_index_set(run)?.fingerprint().to_owned())
    }

    /// Enables bounded process-local retention of discovery results beyond a
    /// run's own [`AiCapabilityDeliveryLimits::maximum_retained_searches`].
    ///
    /// A discover candidate is described by an opaque `candidateReference`
    /// bound to the principal reference, AI session, run, attempt and provider
    /// session that received it, so a cache entry answers only that exact
    /// run, including through a fresh or cloned [`AiCapabilityBrokerSession`].
    /// A later run, or another attempt of the same run, discovers again: a
    /// reference never crosses runs. Only admitted discovery candidates are
    /// retained, server-side; describe still checks the current index,
    /// rehydrates the principal and authorizes the candidate, then issues a
    /// new short-lived binding. Execution bindings, permissions, browse
    /// results and tool results are never cached here. Cloned brokers share
    /// this cache; replacing the broker starts it empty. Entries expire after
    /// an absolute TTL and the oldest searches are evicted at capacity. The
    /// cache is disabled unless this builder is called.
    ///
    /// # Errors
    ///
    /// Rejects TTLs outside one second through seven days or capacities outside
    /// one through 1,024 searches. Each search retains the canonical search bounds.
    pub fn with_discovery_cache(
        mut self,
        ttl: Duration,
        maximum_searches: u16,
    ) -> Result<Self, AiError> {
        if ttl < Duration::seconds(1)
            || ttl > Duration::days(7)
            || !(1..=1_024).contains(&maximum_searches)
        {
            return Err(AiError::InvalidConfiguration(
                "capability discovery cache bounds are invalid".to_owned(),
            ));
        }
        self.discovery_cache = Some(CapabilityDiscoveryCache {
            entries: Arc::new(Mutex::new(VecDeque::new())),
            ttl,
            maximum_searches: usize::from(maximum_searches),
        });
        Ok(self)
    }

    /// Caps the authorized view of one discovery query and the size of each
    /// host policy batch. Unset by default: no view is refused and policy
    /// batches hold at most [`AI_CAPABILITY_BROWSE_POLICY_BATCH`] decisions.
    ///
    /// Every ranked match is decided, in rank order, in policy batches of at
    /// most `maximum` decisions (and never more than
    /// [`AI_CAPABILITY_BROWSE_POLICY_BATCH`]); an entity whose grouped roots
    /// exceed a batch is decided alone, split across policy calls of at most
    /// that size. A query whose authorized view (the
    /// admitted matches with their admitted grouped roots and, in per-root
    /// discovery, each admitted entity) exceeds `maximum` is refused with
    /// [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`]. Denied matches never count
    /// towards it, so the refusal depends only on what the principal may
    /// see. The guarantee covers the response, not timing: policy work grows
    /// with the hidden matches decided. The ceiling is applied before
    /// truncation, so a restricted principal still receives every permitted
    /// candidate of an admitted query.
    ///
    /// # Errors
    ///
    /// Rejects a maximum of zero.
    pub fn with_maximum_discovery_authorizations(mut self, maximum: u32) -> Result<Self, AiError> {
        if maximum == 0 {
            return Err(AiError::InvalidConfiguration(
                "capability discovery authorization bound is invalid".to_owned(),
            ));
        }
        self.maximum_discovery_authorizations =
            Some(usize::try_from(maximum).unwrap_or(usize::MAX));
        Ok(self)
    }

    fn cache_discovery(&self, issued: &IssuedSearch) {
        let Some(cache) = &self.discovery_cache else {
            return;
        };
        let now = self.clock.now();
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.expires_at > now);
        entries.push_back(CachedCapabilityDiscovery {
            issued: issued.clone(),
            expires_at: now + cache.ttl,
        });
        while entries.len() > cache.maximum_searches {
            entries.pop_front();
        }
    }

    /// The cached snapshot that issued `reference` for `capability_id` under
    /// exactly `fence`, with the reference's visible fingerprint.
    fn cached_discovery(
        &self,
        fence: &str,
        capability_id: &AiToolId,
        reference: &str,
    ) -> Option<(Arc<AiCapabilityIndexSetSearchResult>, String)> {
        let cache = self.discovery_cache.as_ref()?;
        let now = self.clock.now();
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.expires_at > now);
        entries
            .iter()
            .rev()
            .find_map(|entry| entry.issued.resolve(capability_id, reference, fence))
    }

    /// Searches current model-safe metadata after rehydrating the principal
    /// and applying current host policy to every candidate.
    ///
    /// Policy runs over the complete ranking through
    /// [`AiCapabilityAuthorityPolicy::authorize_discovery`] and the result
    /// ceiling is applied afterwards, so the result holds the highest-ranked
    /// candidates the principal may use. Each decision must name the exact
    /// ranked entry it decides. The result carries no score, count or
    /// continuation that could reveal unpermitted entries.
    ///
    /// # Errors
    ///
    /// Fails closed on rehydration, index, or policy failure, and with
    /// [`AiError::Forbidden`] when the batch decisions do not match the
    /// ranking one to one. Returns [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`] when a configured authorization
    /// bound is exceeded. Search grants no load or execution authority.
    pub async fn search(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        query: &AiCapabilitySearchQuery,
    ) -> Result<AiCapabilityIndexSetSearchResult, AiError> {
        self.search_admitted(principal_reference, run, query, false, |_, _| true)
            .await
            .map(|(result, _)| result)
    }

    /// [`Self::search`] over the entries `admit` accepts. An entry `admit`
    /// refuses is removed before the authorization bound and before host
    /// policy, exactly as if the index did not hold it. With `per_root`, an
    /// entity entry is replaced by the root entries it groups
    /// ([`AiCapabilityIndexSet::ranked_operation_matches`]).
    async fn search_admitted(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        query: &AiCapabilitySearchQuery,
        per_root: bool,
        admit: impl Fn(&AiCapabilityIndex, &AiCapabilityIndexEntry) -> bool,
    ) -> Result<(AiCapabilityIndexSetSearchResult, Vec<String>), AiError> {
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        let mut ranked = if per_root {
            indexes.ranked_operation_matches(query)?
        } else {
            indexes.ranked_matches(query)?
        };
        ranked.retain(|candidate| admit(candidate.index(), candidate.entry()));
        let kept = Box::pin(self.admit_ranked(&principal, run, &ranked, per_root)).await?;
        // Admission preserves the initial order. Whole-entry removals
        // affect neither other entries' fixed scores nor their ID ties.
        // Only a retained entity with a denied root can change its match
        // or rank. Per-root ranks already depend on the root alone.
        let needs_rerank = !per_root
            && kept.iter().any(|(candidate, admitted)| {
                candidate
                    .entry()
                    .operations
                    .iter()
                    .any(|member| !admitted.contains(&member.capability_id))
            });
        let order = if needs_rerank {
            indexes.rank_admitted(query, &kept)?
        } else {
            (0..kept.len()).collect::<Vec<_>>()
        };
        let (candidates, visible) = order
            .into_iter()
            .take(usize::from(query.maximum_results))
            .map(|position| {
                let (candidate, admitted) = &kept[position];
                (
                    candidate.admitted_candidate(admitted),
                    visible_fingerprint(candidate.entry(), admitted),
                )
            })
            .unzip();
        Ok((
            AiCapabilityIndexSetSearchResult {
                index_set_fingerprint: indexes.fingerprint().to_owned(),
                candidates,
            },
            visible,
        ))
    }

    /// Applies host policy to every ranked match, in rank order, in batches
    /// of at most [`AI_CAPABILITY_BROWSE_POLICY_BATCH`] decisions, or the
    /// host's [`Self::with_maximum_discovery_authorizations`] when it is
    /// lower. An entity whose grouped roots exceed a batch is decided alone,
    /// split across policy calls, before it is admitted.
    ///
    /// The configured authorization ceiling applies to the authorized view
    /// alone: the admitted matches with their admitted grouped roots (and,
    /// per root, their admitted entities). Denied matches never count
    /// towards it, so whether a query is refused as
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`] depends only on what the
    /// principal may see. Hidden matches change how much policy work is
    /// done, never the response.
    async fn admit_ranked<'a>(
        &self,
        principal: &ResolvedPrincipal,
        run: &AiCapabilityRunBinding,
        ranked: &[AiCapabilityRankedMatch<'a>],
        per_root: bool,
    ) -> Result<Vec<(AiCapabilityRankedMatch<'a>, BTreeSet<AiToolId>)>, AiError> {
        let batch_size = self.policy_batch_size();
        let mut kept = Vec::new();
        let mut position = 0;
        while position < ranked.len() {
            let start = position;
            let mut decisions = 0_usize;
            let mut entities = BTreeSet::new();
            while let Some(candidate) = ranked.get(position) {
                let size = 1 + if per_root {
                    candidate.entity().map_or(0, |entity| {
                        usize::from(!entities.contains(&entity.entry().id))
                    })
                } else {
                    candidate.entry().operations.len()
                };
                if position > start && decisions + size > batch_size {
                    break;
                }
                if per_root && let Some(entity) = candidate.entity() {
                    entities.insert(entity.entry().id.clone());
                }
                decisions += size;
                position += 1;
            }
            kept.extend(
                Box::pin(self.admit_matches(
                    principal,
                    run,
                    &ranked[start..position],
                    per_root,
                    decisions,
                ))
                .await?,
            );
            if self
                .maximum_discovery_authorizations
                .is_some_and(|maximum| authorized_view_size(&kept, per_root) > maximum)
            {
                return Err(AiError::InvalidInput(
                    AI_CAPABILITY_DISCOVERY_TOO_BROAD.to_owned(),
                ));
            }
        }
        Ok(kept)
    }

    /// Most decisions one host policy call receives: at most
    /// [`AI_CAPABILITY_BROWSE_POLICY_BATCH`], or the host's
    /// [`Self::with_maximum_discovery_authorizations`] when it is lower.
    fn policy_batch_size(&self) -> usize {
        self.maximum_discovery_authorizations
            .unwrap_or(AI_CAPABILITY_BROWSE_POLICY_BATCH)
            .clamp(1, AI_CAPABILITY_BROWSE_POLICY_BATCH)
    }

    /// Applies host policy to every match, with the entries each depends
    /// on, in calls of at most [`Self::policy_batch_size`] decisions, and
    /// keeps the admitted matches in order, each with the grouped roots
    /// policy admitted.
    ///
    /// The batch size depends only on the matches, never on a decision.
    async fn admit_matches<'a>(
        &self,
        principal: &ResolvedPrincipal,
        run: &AiCapabilityRunBinding,
        ranked: &[AiCapabilityRankedMatch<'a>],
        per_root: bool,
        decisions_capacity: usize,
    ) -> Result<Vec<(AiCapabilityRankedMatch<'a>, BTreeSet<AiToolId>)>, AiError> {
        // One policy batch decides every match together with the entries it
        // depends on: an entity entry's grouped roots follow it, and in
        // per-root ranking a root's entity entry precedes its first root.
        let mut batch = Vec::with_capacity(decisions_capacity);
        let mut slots = Vec::with_capacity(ranked.len());
        let mut entity_slots = BTreeMap::<AiToolId, usize>::new();
        for candidate in ranked {
            let entity_at = if per_root {
                candidate.entity().map(|entity| {
                    *entity_slots
                        .entry(entity.entry().id.clone())
                        .or_insert_with(|| {
                            batch.push(entity);
                            batch.len() - 1
                        })
                })
            } else {
                None
            };
            batch.push(*candidate);
            let at = batch.len() - 1;
            let root_start = batch.len();
            if !per_root {
                batch.extend(candidate.iter_grouped_roots());
            }
            slots.push((at, root_start..batch.len(), entity_at));
        }
        // No policy call decides more than one batch: an entity whose
        // grouped roots exceed it is split across calls, and the decisions
        // are combined before the entity is admitted.
        let mut decisions = Vec::with_capacity(batch.len());
        for part in batch.chunks(self.policy_batch_size()) {
            let decided = self
                .authority
                .authorize_discovery(principal, part, run)
                .await?;
            if decided.len() != part.len()
                || part
                    .iter()
                    .zip(&decided)
                    .any(|(candidate, decision)| decision.capability_id != candidate.entry().id)
            {
                return Err(AiError::Forbidden);
            }
            decisions.extend(decided);
        }
        // An entity is kept only with its admitted roots, and a root only
        // with its admitted entity. Nothing of a denied root is returned.
        let mut kept = Vec::with_capacity(slots.len());
        for (at, roots, entity_at) in slots {
            if !decisions[at].allowed || entity_at.is_some_and(|entity| !decisions[entity].allowed)
            {
                continue;
            }
            let admitted = roots
                .filter(|root| decisions[*root].allowed)
                .map(|root| batch[root].entry().id.clone())
                .collect::<BTreeSet<_>>();
            if batch[at].entry().kind == AiCapabilityKind::GeneratedEntity && admitted.is_empty() {
                continue;
            }
            kept.push((batch[at], admitted));
        }
        Ok(kept)
    }

    /// Loads one exact candidate after fresh principal, current-index, target,
    /// schema, semantic, kind, provider, session, and policy verification.
    ///
    /// # Errors
    ///
    /// Fails closed for revocation, drift, substitution, expiry, or a denied
    /// current host decision.
    pub async fn load(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        search: &AiCapabilityIndexSetSearchResult,
        capability_id: &AiToolId,
    ) -> Result<AiLoadedCapabilityBinding, AiError> {
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        verify_search_binding(&indexes, search)?;
        let candidate = search
            .candidates
            .iter()
            .find(|candidate| &candidate.id == capability_id)
            .ok_or(AiError::Forbidden)?;
        let (index, entry) = indexes.entry(capability_id).ok_or(AiError::Forbidden)?;
        if candidate.kind != entry.kind
            || candidate.capability_fingerprint != entry.capability_fingerprint
            || candidate.entry_fingerprint != entry.fingerprint
        {
            return Err(AiError::Forbidden);
        }
        self.load_entry(&principal, run, &indexes, index, entry)
            .await
    }

    /// Loads the current `entry` of `indexes` for `principal` after fresh
    /// host policy for the entry, its entity and each grouped root. The
    /// caller has already proven that the run holds the selection.
    async fn load_entry(
        &self,
        principal: &ResolvedPrincipal,
        run: &AiCapabilityRunBinding,
        indexes: &AiCapabilityIndexSet,
        index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
    ) -> Result<AiLoadedCapabilityBinding, AiError> {
        let decision = self
            .authority
            .authorize(principal, index, entry, run)
            .await?;
        if !decision.allowed || !valid_binding_value(&decision.policy_fingerprint) {
            return Err(AiError::Forbidden);
        }
        // A root an entity groups is loadable only while host policy also
        // admits its entity, as at discovery.
        let entity_policy_fingerprint = match index.entity_entry_of(&entry.id) {
            Some(entity) => {
                let entity_decision = self
                    .authority
                    .authorize(principal, index, entity, run)
                    .await?;
                if !entity_decision.allowed
                    || !valid_binding_value(&entity_decision.policy_fingerprint)
                {
                    return Err(AiError::Forbidden);
                }
                Some(entity_decision.policy_fingerprint)
            }
            None => None,
        };
        // Each operation of an entity capability is its own root entry, and
        // host policy decides each one. Only admitted operations are loaded.
        let mut operations = Vec::new();
        if entry.kind == AiCapabilityKind::GeneratedEntity {
            for member in &entry.operations {
                let root = index
                    .entry(&member.capability_id)
                    .ok_or(AiError::Forbidden)?;
                let member_decision = self
                    .authority
                    .authorize(principal, index, root, run)
                    .await?;
                if member_decision.allowed
                    && valid_binding_value(&member_decision.policy_fingerprint)
                {
                    operations.push(AiLoadedCapabilityOperation {
                        operation_name: member.operation_name.clone(),
                        capability_id: root.id.clone(),
                        capability_fingerprint: root.capability_fingerprint.clone(),
                    });
                }
            }
            if operations.is_empty() {
                return Err(AiError::Forbidden);
            }
        }
        let nonce = Uuid::new_v4();
        let admitted = operations
            .iter()
            .map(|operation| operation.capability_id.clone())
            .collect::<BTreeSet<_>>();
        Ok(AiLoadedCapabilityBinding {
            reference: hash_json(&json!({
                "version": 2,
                "nonce": nonce,
                "capability": entry.id,
                "run": run.run_id,
                "attempt": run.attempt_id,
            })),
            visible_fingerprint: visible_fingerprint(entry, &admitted),
            operations,
            described_roots_only: false,
            entity_policy_fingerprint,
            nonce,
            principal_reference_fingerprint: principal_reference_fingerprint(principal.reference()),
            capability_id: entry.id.clone(),
            capability_kind: entry.kind,
            capability_fingerprint: entry.capability_fingerprint.clone(),
            approval: entry.approval,
            entry_fingerprint: entry.fingerprint.clone(),
            index_set_fingerprint: indexes.fingerprint().to_owned(),
            index_fingerprint: index.fingerprint().to_owned(),
            schema_fingerprint: index.schema_fingerprint().to_owned(),
            semantic_catalogue_fingerprint: index.semantic_catalogue_fingerprint().to_owned(),
            target_policy_fingerprint: index.target_policy_fingerprint().to_owned(),
            policy_fingerprint: decision.policy_fingerprint,
            session_id: run.session_id,
            run_id: run.run_id,
            attempt_id: run.attempt_id,
            lease_generation: run.lease_generation,
            provider_kind: run.provider_kind.clone(),
            provider_session_fingerprint: run.provider_session_fingerprint.clone(),
            expires_at: self.clock.now() + self.loaded_ttl,
        })
    }

    /// Revalidates a loaded handle immediately before ordinary broker
    /// execution. Permission removal after discovery or loading takes effect.
    ///
    /// # Errors
    ///
    /// Fails closed with [`AiError::Forbidden`] on expiry, revocation, or any
    /// cross-run/provider/principal substitution. Drift of the capability,
    /// entry, index, schema, catalogue, target-policy or host-policy
    /// fingerprint since the handle was loaded also fails closed, with
    /// [`AiError::InvalidInput`] carrying [`AI_CAPABILITY_STALE`]: nothing
    /// executes and the caller must describe the capability again. Drift is
    /// checked only after the handle is proven to belong to this principal
    /// and run, and a current denial is never reported as drift when the
    /// fingerprints are unchanged.
    pub async fn authorize_execution(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
    ) -> Result<(), AiError> {
        self.authorize_loaded(principal_reference, run, loaded)
            .await
            .map(|_| ())
    }

    async fn authorize_loaded(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
    ) -> Result<(ResolvedPrincipal, Arc<AiCapabilityIndexSet>), AiError> {
        self.verify_loaded_fence(principal_reference, run, loaded)?;
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        {
            let (index, entry) = indexes
                .entry(&loaded.capability_id)
                .ok_or_else(stale_capability)?;
            if loaded.capability_kind != entry.kind {
                return Err(AiError::Forbidden);
            }
            if loaded.capability_fingerprint != entry.capability_fingerprint
                || loaded.entry_fingerprint != entry.fingerprint
                || loaded.index_set_fingerprint != indexes.fingerprint()
                || loaded.index_fingerprint != index.fingerprint()
                || loaded.schema_fingerprint != index.schema_fingerprint()
                || loaded.semantic_catalogue_fingerprint != index.semantic_catalogue_fingerprint()
                || loaded.target_policy_fingerprint != index.target_policy_fingerprint()
            {
                return Err(stale_capability());
            }
            let decision = self
                .authority
                .authorize(&principal, index, entry, run)
                .await?;
            if !decision.allowed {
                return Err(AiError::Forbidden);
            }
            if decision.policy_fingerprint != loaded.policy_fingerprint {
                return Err(stale_capability());
            }
            // A grouped root also needs its entity admitted, with the policy
            // fingerprint recorded at load.
            match (
                index.entity_entry_of(&entry.id),
                &loaded.entity_policy_fingerprint,
            ) {
                (None, None) => {}
                (Some(entity), Some(recorded)) => {
                    let entity_decision = self
                        .authority
                        .authorize(&principal, index, entity, run)
                        .await?;
                    if !entity_decision.allowed {
                        return Err(AiError::Forbidden);
                    }
                    if &entity_decision.policy_fingerprint != recorded {
                        return Err(stale_capability());
                    }
                }
                _ => return Err(stale_capability()),
            }
        }
        Ok((principal, indexes))
    }

    /// Proves that `loaded` belongs to this principal reference and run and
    /// has not expired.
    fn verify_loaded_fence(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
    ) -> Result<(), AiError> {
        if principal_reference_fingerprint(principal_reference)
            != loaded.principal_reference_fingerprint
            || self.clock.now() > loaded.expires_at
            || loaded.session_id != run.session_id
            || loaded.run_id != run.run_id
            || loaded.attempt_id != run.attempt_id
            || run.lease_generation < loaded.lease_generation
            || loaded.provider_kind != run.provider_kind
            || loaded.provider_session_fingerprint != run.provider_session_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    /// Read the index for every well-formed reference, including unknown
    /// references, before looking up session state. No hidden reference can
    /// cause an extra call to a host index or principal source.
    fn loaded_operation_snapshot(
        &self,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        reference: &str,
    ) -> Result<LoadedOperationSnapshot, AiError> {
        let indexes = self.current_index_set(run).map_err(|_| stale_selection())?;
        let loaded = session
            .loaded(reference)
            .filter(|loaded| {
                self.clock.now() <= loaded.expires_at && session.reaches_loaded_kind(loaded)
            })
            .ok_or_else(stale_selection)?;
        Ok(LoadedOperationSnapshot { indexes, loaded })
    }

    /// Resolves and authorizes the root one broker call addresses.
    ///
    /// An entity capability needs `operation` unless exactly one of its
    /// operations was loaded; any other capability has one operation, its
    /// own, and `operation` may only name it.
    ///
    /// Every call, whether or not anything has changed, loads the capability
    /// again from the current index under current policy: the entry, its
    /// entity and each grouped root are authorized, so the chosen root is
    /// never reached on the entity's decision alone. A denied entry, entity
    /// or chosen root is [`AiError::Forbidden`]. Then what this principal is
    /// now shown ([`visible_fingerprint`], including every admitted sibling
    /// root) must equal what it was shown at load, or the call is
    /// [`AI_CAPABILITY_STALE`]. The outcome therefore depends only on what the
    /// principal can see, never on whether state hidden from it drifted. The
    /// session's binding is replaced by the current one, under the same
    /// `loadedReference` and expiry, and the call proceeds against the exact
    /// current capability.
    async fn authorize_loaded_operation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        snapshot: &LoadedOperationSnapshot,
        operation: Option<&str>,
    ) -> Result<LoadedTarget, AiError> {
        let (target, current) = self
            .prepare_loaded_operation(principal_reference, run, session, snapshot, operation)
            .await?;
        session.replace_loaded(current);
        Ok(target)
    }

    async fn prepare_loaded_operation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        snapshot: &LoadedOperationSnapshot,
        operation: Option<&str>,
    ) -> Result<(LoadedTarget, AiLoadedCapabilityBinding), AiError> {
        let LoadedOperationSnapshot { indexes, loaded } = snapshot;
        let (index, entry) = indexes
            .entry(&loaded.capability_id)
            .ok_or_else(stale_selection)?;
        if !session.brokers_entry(index, entry) {
            return Err(stale_selection());
        }
        self.verify_loaded_fence(principal_reference, run, loaded)?;
        if entry.kind != loaded.capability_kind {
            return Err(AiError::Forbidden);
        }
        let principal = self.rehydrate(principal_reference).await?;
        let mut current = self
            .load_entry(&principal, run, indexes, index, entry)
            .await?;
        let selected = if loaded.capability_kind == AiCapabilityKind::GeneratedEntity {
            let selected = match operation {
                Some(name) => loaded
                    .operations
                    .iter()
                    .find(|candidate| candidate.operation_name == name),
                None if loaded.operations.len() == 1 => loaded.operations.first(),
                None => None,
            };
            Some(selected.ok_or_else(invalid_operation)?)
        } else {
            None
        };
        let target = match selected {
            Some(selected) => {
                // The chosen root itself must still be admitted.
                let admitted = current
                    .operations
                    .iter()
                    .find(|candidate| candidate.operation_name == selected.operation_name)
                    .ok_or(AiError::Forbidden)?;
                let root = index
                    .entry(&admitted.capability_id)
                    .ok_or_else(stale_capability)?;
                if root.id != selected.capability_id
                    || root.kind != AiCapabilityKind::GeneratedQuery
                {
                    return Err(stale_capability());
                }
                LoadedTarget {
                    capability_id: root.id.clone(),
                    capability_kind: root.kind,
                    capability_fingerprint: root.capability_fingerprint.clone(),
                    contract_fingerprint: root.contract_fingerprint.clone(),
                    operation_name: root.operation_name.clone(),
                }
            }
            None => {
                if operation.is_some_and(|name| name != entry.operation_name) {
                    return Err(invalid_operation());
                }
                LoadedTarget {
                    capability_id: entry.id.clone(),
                    capability_kind: entry.kind,
                    capability_fingerprint: entry.capability_fingerprint.clone(),
                    contract_fingerprint: entry.contract_fingerprint.clone(),
                    operation_name: entry.operation_name.clone(),
                }
            }
        };
        if current.visible_fingerprint != loaded.visible_fingerprint {
            return Err(stale_capability());
        }
        // The visibility hash checks the whole admitted entity view. A
        // refresh of an inline description must still hold only its advertised roots.
        if loaded.described_roots_only {
            current.operations.retain(|operation| {
                loaded
                    .operations
                    .iter()
                    .any(|described| described.capability_id == operation.capability_id)
            });
            current.described_roots_only = true;
        }
        current.nonce = loaded.nonce;
        current.reference.clone_from(&loaded.reference);
        current.expires_at = loaded.expires_at;
        Ok((target, current))
    }

    async fn rehydrate(
        &self,
        reference: &PrincipalReference,
    ) -> Result<ResolvedPrincipal, AiError> {
        crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)
    }

    /// Re-runs this broker's own admission of one generated subscription a
    /// durable wait was registered through, for the run that registered it.
    ///
    /// The wait service calls this at every claim, delivery and resumption
    /// of a broker-routed wait, after the run's broker session is gone. It
    /// rehydrates the principal, requires the current index for `run` to
    /// still hold the exact subscription entry (same identity, kind and
    /// capability fingerprint, from an index compiled in process from a
    /// typed subscription catalogue), and requires current host capability
    /// policy to still admit that entry for `run`. It authorizes nothing by
    /// itself.
    ///
    /// # Errors
    ///
    /// Returns [`AI_CAPABILITY_STALE`] when the entry was removed, replaced
    /// or lost its in-process proof, [`AiError::Forbidden`] when host policy
    /// no longer admits it, [`AiError::ReauthorizationFailed`] when the
    /// principal cannot be rehydrated, and propagates an index failure.
    pub(crate) async fn readmit_brokered_subscription(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
    ) -> Result<String, AiError> {
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        let (index, entry) =
            current_subscription_entry(&indexes, capability_id, capability_fingerprint)?;
        let decision = self
            .authority
            .authorize(&principal, index, entry, run)
            .await?;
        if !decision.allowed || !valid_binding_value(&decision.policy_fingerprint) {
            return Err(AiError::Forbidden);
        }
        // A subscription an entity groups would be admitted only with its
        // entity, as at discovery.
        if let Some(entity) = index.entity_entry_of(&entry.id) {
            let decision = self
                .authority
                .authorize(&principal, index, entity, run)
                .await?;
            if !decision.allowed || !valid_binding_value(&decision.policy_fingerprint) {
                return Err(AiError::Forbidden);
            }
        }
        // Host policy awaited: the entry it admitted must still be current.
        // The index is read again after the last await, so an entry removed
        // or replaced while policy was decided is stale.
        let indexes = self.current_index_set(run)?;
        current_subscription_entry(&indexes, capability_id, capability_fingerprint)?;
        // The index set this admission was finally decided against, so a
        // caller can prove later that it is still current.
        Ok(indexes.fingerprint().to_owned())
    }
}

/// The current index entry of one brokered generated subscription: present,
/// still a subscription with exactly `capability_fingerprint`, and from an
/// index compiled in process from a typed subscription catalogue.
fn current_subscription_entry<'a>(
    indexes: &'a AiCapabilityIndexSet,
    capability_id: &AiToolId,
    capability_fingerprint: &str,
) -> Result<(&'a AiCapabilityIndex, &'a AiCapabilityIndexEntry), AiError> {
    let (index, entry) = indexes.entry(capability_id).ok_or_else(stale_capability)?;
    if entry.kind != AiCapabilityKind::GeneratedSubscription
        || entry.capability_fingerprint != capability_fingerprint
        || !index.subscriptions_checked_against_finished_schema()
    {
        return Err(stale_capability());
    }
    Ok((index, entry))
}

fn verify_search_binding(
    indexes: &AiCapabilityIndexSet,
    search: &AiCapabilityIndexSetSearchResult,
) -> Result<(), AiError> {
    if search.index_set_fingerprint != indexes.fingerprint() {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

fn valid_binding_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn principal_reference_fingerprint(reference: &PrincipalReference) -> String {
    let encoded = serde_json::to_vec(reference)
        .expect("PrincipalReference contains only serializable safe reference values");
    hex::encode(Sha256::digest(encoded))
}

fn hash_json(value: &serde_json::Value) -> String {
    let encoded = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(Sha256::digest(encoded))
}

/// One frozen capability-broker meta-operation.
///
/// The five operations are the complete crate-owned broker surface. Resolving
/// an operation from a tool identifier is discovery, not authorization: every
/// dispatch still rehydrates the principal, reapplies current host policy and,
/// for [`Self::Execute`] only, passes through ordinary resolver authorization.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCapabilityBrokerOperation {
    /// Bounded authority-neutral search over the current compact index.
    Discover,
    /// Bounded hierarchical listing of the current compact index.
    Browse,
    /// Load one exact current capability and return its planning contract.
    Describe,
    /// Expand one named type of a loaded capability's signature.
    DescribeType,
    /// Execute one previously loaded exact capability through a closed plan.
    Execute,
}

impl AiCapabilityBrokerOperation {
    /// Resolves the frozen broker operation for one stable tool identifier.
    ///
    /// Returns `None` for every ordinary registered capability.
    pub fn from_tool_id(tool_id: &AiToolId) -> Option<Self> {
        match tool_id.as_str() {
            AI_CAPABILITY_DISCOVER_TOOL_ID => Some(Self::Discover),
            AI_CAPABILITY_BROWSE_TOOL_ID => Some(Self::Browse),
            AI_CAPABILITY_DESCRIBE_TOOL_ID => Some(Self::Describe),
            AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID => Some(Self::DescribeType),
            AI_CAPABILITY_EXECUTE_TOOL_ID => Some(Self::Execute),
            _ => None,
        }
    }

    /// Frozen stable tool identifier for this operation.
    pub const fn tool_id(self) -> &'static str {
        match self {
            Self::Discover => AI_CAPABILITY_DISCOVER_TOOL_ID,
            Self::Browse => AI_CAPABILITY_BROWSE_TOOL_ID,
            Self::Describe => AI_CAPABILITY_DESCRIBE_TOOL_ID,
            Self::DescribeType => AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
            Self::Execute => AI_CAPABILITY_EXECUTE_TOOL_ID,
        }
    }

    /// Whether this operation can reach an application resolver.
    ///
    /// Only [`Self::Execute`] can. Discovery, browse, describe and
    /// describe-type return bounded authority-neutral metadata and grant no
    /// execution authority.
    pub const fn reaches_resolver(self) -> bool {
        matches!(self, Self::Execute)
    }
}

/// Returns the five frozen fixed-broker definitions: discover, browse,
/// describe, describe-type and execute.
///
/// The definitions are crate-authored and deterministic: a host installs them
/// verbatim and cannot widen, rename, or re-fingerprint the broker surface.
/// They depend only on [`AI_CAPABILITY_BROKER_VERSION`] and never on a
/// catalogue or schema fingerprint, so they are identical before and after any
/// catalogue change.
pub fn capability_broker_definitions() -> Vec<ModelToolDefinition> {
    fixed_broker_definitions()
}

pub(crate) fn is_broker_surface_definition(definition: &ModelToolDefinition) -> bool {
    static FIXED: std::sync::LazyLock<Vec<ModelToolDefinition>> =
        std::sync::LazyLock::new(fixed_broker_definitions);
    if FIXED.contains(definition) {
        return true;
    }
    if definition.tool_id != AI_CAPABILITY_DISCOVER_TOOL_ID
        || !crate::valid_sha256(&definition.fingerprint)
    {
        return false;
    }
    // The client-deferred plan checks the exact index-bound fingerprint.
    // This boundary verifies that only the crate-owned broker shape is offered.
    let mut discovery = discovery_definition(None);
    discovery.fingerprint.clone_from(&definition.fingerprint);
    &discovery == definition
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

/// Derives one deterministic bounded provider alias for a capability ID.
///
/// Provider function names are limited to 64 bytes of `[A-Za-z0-9_-]`. The
/// alias substitutes unsafe bytes and, when truncation is required, appends a
/// stable short digest of the complete identifier, so two distinct
/// capabilities can never collide on one alias. The alias is a naming
/// convention only and grants nothing.
pub fn capability_provider_alias(tool_id: &AiToolId) -> String {
    let sanitized = tool_id
        .as_str()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect::<String>();
    if sanitized.len() <= 64 {
        return sanitized;
    }
    let digest = hex::encode(Sha256::digest(tool_id.as_str().as_bytes()));
    format!("{}_{}", &sanitized[..47], &digest[..16])
}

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
struct BrokerSessionState {
    /// Retained discover and browse results, each with the references it
    /// issued.
    searches: VecDeque<IssuedSearch>,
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
    inner: Arc<Mutex<BrokerSessionState>>,
    limits: AiCapabilityDeliveryLimits,
    brokered_static_tools: Arc<BTreeSet<String>>,
    inline_describe_schema: bool,
    scoped_discovery_descriptions: bool,
    brokered_mutations: bool,
    /// Hierarchical rules a classified coordinator bound for brokered
    /// mutations. Without them no mutation is discoverable or executable.
    ///
    /// A value, not shared state: binding returns a new session for the
    /// classified turn alone, so a clone taken before binding, or one a
    /// read-only plan holds, never inherits another plan's rules.
    mutation_rules: Option<Arc<crate::AiResolvedRuleSet>>,
    brokered_subscriptions: bool,
    changed_where_ceiling: DataClassification,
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

    fn brokers_static_entry(&self, entry: &AiCapabilityIndexEntry) -> bool {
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
    fn brokers_mutation_entry(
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
    /// correction [`AI_CAPABILITY_SUBSCRIPTION_UNROUTED`], so nothing waits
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
    fn brokers_subscription_entry(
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
    fn brokers_candidate(&self, candidate: &crate::AiCapabilitySearchCandidate) -> bool {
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
    fn reaches_loaded_kind(&self, loaded: &AiLoadedCapabilityBinding) -> bool {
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
    fn brokers_entry(&self, index: &AiCapabilityIndex, entry: &AiCapabilityIndexEntry) -> bool {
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

    fn record_search(&self, issued: IssuedSearch) {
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
    fn issued_reference(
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
    fn replace_loaded(&self, binding: AiLoadedCapabilityBinding) {
        let mut state = self.state();
        if let Some((_, held)) = state
            .loaded
            .iter_mut()
            .find(|(reference, _)| reference == &binding.reference)
        {
            *held = binding;
        }
    }

    fn record_loaded(&self, binding: AiLoadedCapabilityBinding, described: bool) {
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

    fn record_deferred_search(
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

    fn deferred_installation_pending(&self) -> bool {
        self.state().deferred_installation_pending
    }

    fn complete_deferred_installation(&self) {
        self.state().deferred_installation_pending = false;
    }

    fn loaded(&self, reference: &str) -> Option<AiLoadedCapabilityBinding> {
        self.state()
            .loaded
            .iter()
            .find(|(existing, _)| existing == reference)
            .map(|(_, binding)| binding.clone())
    }

    fn record_browse(&self, issued: Option<IssuedSearch>) {
        let mut state = self.state();
        state.amplification.browse_calls = state.amplification.browse_calls.saturating_add(1);
        if let Some(issued) = issued {
            self.retain_search(&mut state, issued);
        }
    }

    fn record_continuation(&self, handle: String, continuation: BrokerContinuation) {
        let mut state = self.state();
        state.continuations.push_back((handle, continuation));
        while state.continuations.len() > AI_CAPABILITY_MAXIMUM_CONTINUATIONS {
            state.continuations.pop_front();
        }
    }

    fn continuation(&self, handle: &str) -> Option<BrokerContinuation> {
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

    fn record_execute(&self) {
        let mut state = self.state();
        state.amplification.execute_calls = state.amplification.execute_calls.saturating_add(1);
    }

    fn record_describe_type(&self) {
        let mut state = self.state();
        state.amplification.describe_type_calls =
            state.amplification.describe_type_calls.saturating_add(1);
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerDiscoverArguments {
    text: String,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    kind: Option<AiCapabilityKind>,
    #[serde(default)]
    entity_or_class: Option<String>,
    maximum_results: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerDescribeArguments {
    capability_id: String,
    #[serde(default)]
    candidate_reference: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerDescribeTypeArguments {
    loaded_reference: String,
    #[serde(default)]
    operation: Option<String>,
    #[serde(rename = "type")]
    type_name: String,
    #[serde(default)]
    offset: Option<u32>,
    #[serde(default)]
    limit: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerExecuteArgument {
    /// Dot-separated GraphQL input path. Decimal path components address
    /// bounded list positions, for example `filter.and.0.status.eq`.
    name: String,
    value: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerRelationshipArguments {
    path: String,
    #[serde(default)]
    arguments: Vec<BrokerExecuteArgument>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerRelationshipMaximumItems {
    path: String,
    maximum_items: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerExecuteArguments {
    loaded_reference: String,
    #[serde(default)]
    operation: Option<String>,
    #[serde(default)]
    arguments: Vec<BrokerExecuteArgument>,
    #[serde(default)]
    selections: Vec<String>,
    #[serde(default)]
    relationship_arguments: Vec<BrokerRelationshipArguments>,
    #[serde(default)]
    relationship_maximum_items: Vec<BrokerRelationshipMaximumItems>,
    #[serde(default)]
    maximum_items: Option<u32>,
    #[serde(default)]
    continuation: Option<String>,
    #[serde(default)]
    observation: Option<BrokerObservation>,
}

/// Bounded observation of one brokered subscription wait. The subscription
/// compiler checks every value against the exact capability.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerObservation {
    timeout_seconds: u32,
    maximum_events: u32,
    #[serde(default)]
    condition: Option<BrokerObservationCondition>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerObservationCondition {
    field: String,
    operator: String,
    value: serde_json::Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum BrowseLevel {
    Namespaces,
    Capabilities,
    Operations,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrokerBrowseArguments {
    level: BrowseLevel,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    entity: Option<String>,
    #[serde(default)]
    offset: Option<u32>,
    #[serde(default)]
    limit: Option<u16>,
}

/// The page of a browse that lists nothing: identical for an unknown
/// filter, a filter policy denies and a browse over the work bound.
fn empty_browse_page(level: BrowseLevel) -> serde_json::Value {
    match level {
        BrowseLevel::Namespaces => json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "level": "namespaces",
            "nextOffset": null,
            "namespaces": [],
        }),
        BrowseLevel::Capabilities => json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "level": "capabilities",
            "nextOffset": null,
            "capabilities": [],
        }),
        BrowseLevel::Operations => json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "level": "operations",
            "nextOffset": null,
            "capability": null,
            "operations": [],
        }),
    }
}

/// Model-facing fixed-broker candidate of discover or browse: the
/// admitted candidate's metadata with an opaque `candidateReference`, never
/// an index or entry fingerprint, and the entity's operation list only where
/// `with_operations` asks for it.
fn fixed_candidate_value(
    candidate: &crate::AiCapabilitySearchCandidate,
    reference: &CandidateReference,
    with_operations: bool,
) -> serde_json::Value {
    let mut value = candidate_value(candidate);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "candidateReference".to_owned(),
            json!(reference.reference.as_str()),
        );
        if !with_operations {
            object.remove("operations");
        }
    }
    value
}

/// One opaque candidate reference a discover or browse call issued: the
/// model-facing reference, the capability it names and the
/// [`visible_fingerprint`] of that candidate as it was shown.
#[derive(Clone, Debug)]
struct CandidateReference {
    reference: String,
    capability_id: AiToolId,
    visible_fingerprint: String,
}

impl CandidateReference {
    /// A fresh random reference to `candidate`, shown as
    /// `visible_fingerprint` describes. The reference hashes no index, entry
    /// or policy fingerprint, so nothing about entries the principal may not
    /// see enters it.
    fn issue(candidate: &crate::AiCapabilitySearchCandidate, visible_fingerprint: String) -> Self {
        Self {
            reference: hash_json(&json!({
                "version": 1,
                "nonce": Uuid::new_v4(),
                "capability": candidate.id,
            })),
            capability_id: candidate.id.clone(),
            visible_fingerprint,
        }
    }
}

/// One discover or browse result a run was given: the exact search snapshot
/// the model was shown, the fence of the run it was issued to, and the
/// references it issued. A reference resolves only against this snapshot,
/// and only while it is retained.
#[derive(Clone, Debug)]
struct IssuedSearch {
    fence: String,
    search: Arc<AiCapabilityIndexSetSearchResult>,
    references: Vec<CandidateReference>,
}

impl IssuedSearch {
    fn resolve(
        &self,
        capability_id: &AiToolId,
        reference: &str,
        fence: &str,
    ) -> Option<(Arc<AiCapabilityIndexSetSearchResult>, String)> {
        if self.fence != fence {
            return None;
        }
        self.references
            .iter()
            .find(|issued| issued.reference == reference && &issued.capability_id == capability_id)
            .map(|issued| (Arc::clone(&self.search), issued.visible_fingerprint.clone()))
    }
}

/// Fence of one candidate reference: the principal reference and the
/// session, run, attempt and provider session it was issued to. A reference
/// presented under any other binding, through a reused or cloned session or
/// the discovery cache, resolves nothing.
fn candidate_reference_fence(
    principal_reference: &PrincipalReference,
    run: &AiCapabilityRunBinding,
) -> String {
    hash_json(&json!({
        "version": 1,
        "principal": principal_reference_fingerprint(principal_reference),
        "session": run.session_id,
        "run": run.run_id,
        "attempt": run.attempt_id,
        "provider": run.provider_kind,
        "providerSession": run.provider_session_fingerprint,
    }))
}

fn valid_browse_name(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

/// Server-held state of one continued page: the exact query of its first
/// page and the resolver cursor of the next one. Never model-visible, and
/// its `Debug` output redacts the cursor.
#[derive(Clone)]
struct BrokerContinuation {
    loaded_reference: String,
    capability_id: AiToolId,
    /// Model-facing contract of the first page's root.
    contract_fingerprint: String,
    operation_name: String,
    plan: serde_json::Value,
    cursor: String,
    page: u16,
    expires_at: OffsetDateTime,
    chain: ContinuationChain,
}

impl std::fmt::Debug for BrokerContinuation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrokerContinuation")
            .field("loaded_reference", &self.loaded_reference)
            .field("capability_id", &self.capability_id)
            .field("operation_name", &self.operation_name)
            .field("cursor", &REDACTED_CURSOR)
            .field("page", &self.page)
            .field("expires_at", &self.expires_at)
            .field("chain", &self.chain)
            .finish_non_exhaustive()
    }
}

/// Placeholder `Debug` output for a resolver keyset cursor.
const REDACTED_CURSOR: &str = "<redacted cursor>";

/// Executions one continuation chain has used, shared by every handle of the
/// chain so reused or concurrent handles draw on one budget of
/// [`AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES`] executions.
#[derive(Clone, Debug)]
struct ContinuationChain(Arc<std::sync::atomic::AtomicU16>);

impl ContinuationChain {
    fn first_page() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicU16::new(1)))
    }

    fn exhausted(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
            >= AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES
    }

    /// Reserves one execution, or refuses once the chain's budget is spent.
    fn reserve(&self) -> bool {
        self.0
            .fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |used| (used < AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES).then_some(used + 1),
            )
            .is_ok()
    }

    /// Returns one reserved execution that never reached the executor.
    fn release(&self) {
        let _ = self.0.fetch_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |used| used.checked_sub(1),
        );
    }
}

/// Server-held state of one continued page an execution carries: the
/// cursor, its page number, the handle and its expiry, and whether the
/// execution's reserved budget was returned on refusal.
#[derive(Clone)]
struct ContinuedPage {
    cursor: String,
    page: u16,
    handle: String,
    expires_at: OffsetDateTime,
    released: Arc<std::sync::atomic::AtomicBool>,
}

fn valid_graphql_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

fn valid_broker_selection_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.chars().any(char::is_control)
        && value.split('.').count() <= 12
        && value.split('.').all(valid_graphql_name)
}

fn insert_broker_argument(
    root: &mut serde_json::Value,
    path: &str,
    value: serde_json::Value,
    seen: &mut BTreeSet<String>,
) -> Result<(), AiError> {
    if path.is_empty() || path.len() > 256 || !seen.insert(path.to_owned()) {
        return Err(malformed_broker_arguments());
    }
    if !matches!(
        value,
        serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::String(_)
    ) {
        return Err(malformed_broker_arguments());
    }
    let segments = path.split('.').collect::<Vec<_>>();
    if segments.is_empty()
        || segments.len() > 12
        || !valid_graphql_name(segments[0])
        || segments.iter().any(|segment| {
            segment.is_empty()
                || (!valid_graphql_name(segment)
                    && segment.parse::<usize>().map_or(true, |index| {
                        index >= AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES
                    }))
        })
    {
        return Err(malformed_broker_arguments());
    }
    insert_broker_argument_segments(root, &segments, value)
}

fn insert_broker_argument_segments(
    current: &mut serde_json::Value,
    segments: &[&str],
    value: serde_json::Value,
) -> Result<(), AiError> {
    let Some((segment, remaining)) = segments.split_first() else {
        return Err(malformed_broker_arguments());
    };
    let final_segment = remaining.is_empty();
    match current {
        serde_json::Value::Object(object) => {
            if !valid_graphql_name(segment) {
                return Err(malformed_broker_arguments());
            }
            if final_segment {
                if object.insert((*segment).to_owned(), value).is_some() {
                    return Err(malformed_broker_arguments());
                }
                return Ok(());
            }
            let next_is_index = remaining[0].parse::<usize>().is_ok();
            let child = object.entry((*segment).to_owned()).or_insert_with(|| {
                if next_is_index {
                    serde_json::Value::Array(Vec::new())
                } else {
                    serde_json::Value::Object(serde_json::Map::new())
                }
            });
            insert_broker_argument_segments(child, remaining, value)
        }
        serde_json::Value::Array(array) => {
            let index = segment
                .parse::<usize>()
                .ok()
                .filter(|index| *index < AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES)
                .ok_or_else(malformed_broker_arguments)?;
            if array.len() <= index {
                array.resize(index + 1, serde_json::Value::Null);
            }
            if final_segment {
                if !array[index].is_null() {
                    return Err(malformed_broker_arguments());
                }
                array[index] = value;
                return Ok(());
            }
            if array[index].is_null() {
                array[index] = if remaining[0].parse::<usize>().is_ok() {
                    serde_json::Value::Array(Vec::new())
                } else {
                    serde_json::Value::Object(serde_json::Map::new())
                };
            }
            insert_broker_argument_segments(&mut array[index], remaining, value)
        }
        _ => Err(malformed_broker_arguments()),
    }
}

/// Safe [`AiError::InvalidInput`] message for a broker selection this run does
/// not hold: an identifier discovery never returned to it, an unknown or
/// expired `loadedReference`, or lost process-local broker state.
///
/// The model-facing code is `selection_stale`
/// ([`crate::AiApplicationToolFailureCode::SelectionStale`]). It says nothing
/// about whether the named capability exists, so it cannot be used to probe
/// for capabilities the current principal cannot see.
pub const AI_CAPABILITY_SELECTION_STALE: &str = "broker capability selection is stale";

/// Safe [`AiError::InvalidInput`] message for a broker execute that resolved
/// to a generated mutation on a path that cannot route consequential calls.
///
/// The model-facing code is `invalid_arguments` with a fixed correction:
/// nothing was executed and this run cannot request the change. Only a
/// classified supervised coordinator routes brokered mutations.
pub const AI_CAPABILITY_CONSEQUENTIAL_UNROUTED: &str =
    "broker capability requires a classified coordinator";

/// Safe [`AiError::InvalidInput`] message for a broker execute that resolved
/// to a generated subscription on a path that does not register durable
/// waits.
///
/// The model-facing code is `invalid_arguments` with a fixed correction:
/// nothing waited or ran. A brokered subscription becomes a wait only when
/// the host routes the call to
/// [`crate::OrmAiSubscriptionWaitService::register_wait`]
/// ([`AiCapabilityBrokerSession::holds_loaded_subscription`]); both
/// coordinators' read paths refuse it.
pub const AI_CAPABILITY_SUBSCRIPTION_UNROUTED: &str =
    "broker capability requires a durable subscription wait";

/// Safe [`AiError::InvalidInput`] message for a selection the run does hold
/// whose index, schema, catalogue, entry, capability or policy fingerprint no
/// longer matches the current published state.
///
/// The model-facing code is `capability_stale`
/// ([`crate::AiApplicationToolFailureCode::CapabilityStale`]): the earlier
/// candidate, planning contract and `loadedReference` are void, and the model
/// must discover and describe again. It is reported only for a candidate the
/// current principal was already shown or a capability it already loaded, so
/// it reveals no capability the principal could not see.
pub const AI_CAPABILITY_STALE: &str = "broker capability is stale";

/// Safe [`AiError::InvalidInput`] message for a `describe_type` or `execute`
/// call whose `operation` is not one the loaded capability's description
/// returned, or that omits it where the capability has several.
///
/// The model-facing code is `invalid_arguments` with a fixed correction. It
/// is reported only for a capability the run holds, after its loaded
/// reference was matched, and names no operation.
pub const AI_CAPABILITY_OPERATION_INVALID: &str =
    "broker capability operation is not one the description returned";

/// Safe [`AiError::InvalidInput`] message for a `describe_type` call naming a
/// type the loaded operation's signature does not define.
///
/// The model-facing code is `invalid_arguments` with a fixed correction.
pub const AI_CAPABILITY_TYPE_UNKNOWN: &str =
    "broker capability type is not defined by the signature";

/// Whether index metadata admits a reviewed static tool to the fixed broker.
/// The registered descriptor is checked again before describe and execute.
/// The reviewed classification a generated mutation is admitted at: an
/// approval-required mutation is a one-shot supervised write and an
/// automatic one an approval-free autonomous write. A prohibited mutation,
/// or any other approval rule, has none.
pub(crate) fn brokered_mutation_binding(
    approval: AiApprovalRule,
) -> Option<(crate::ToolMaturity, AiApprovalRule)> {
    match approval {
        AiApprovalRule::OneShot => Some((
            crate::ToolMaturity::SupervisedWrite,
            AiApprovalRule::OneShot,
        )),
        AiApprovalRule::None => Some((crate::ToolMaturity::AutonomousWrite, AiApprovalRule::None)),
        _ => None,
    }
}

fn brokerable_static_entry(entry: &AiCapabilityIndexEntry) -> bool {
    entry.kind == AiCapabilityKind::ReviewedStatic
        && entry.risk == AiToolRisk::ReadOnly
        && entry.approval == AiApprovalRule::None
        && entry.result_classification < DataClassification::Restricted
}

fn stale_selection() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_SELECTION_STALE.to_owned())
}

fn stale_capability() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_STALE.to_owned())
}

/// Size of an authorized discovery view: each admitted match with its
/// admitted grouped roots and, per root, each distinct admitted entity.
fn authorized_view_size(
    kept: &[(AiCapabilityRankedMatch<'_>, BTreeSet<AiToolId>)],
    per_root: bool,
) -> usize {
    let entities = if per_root {
        kept.iter()
            .filter_map(|(candidate, _)| candidate.entity().map(|entity| entity.entry().id.clone()))
            .collect::<BTreeSet<_>>()
            .len()
    } else {
        0
    };
    kept.iter()
        .map(|(_, admitted)| 1 + admitted.len())
        .sum::<usize>()
        + entities
}

/// Fingerprint of what one principal is shown of `entry`: its model-facing
/// metadata and contract fingerprint and, for an entity, exactly the
/// `admitted` roots with theirs.
///
/// It covers nothing host policy hides and no catalogue-wide fingerprint, so
/// an edit to a root the principal is denied, to another capability or to
/// another target leaves it unchanged. It decides only whether a held
/// selection is reported as [`AI_CAPABILITY_STALE`]; execution always binds
/// the exact current capability.
fn visible_fingerprint(entry: &AiCapabilityIndexEntry, admitted: &BTreeSet<AiToolId>) -> String {
    let entity = entry.kind == AiCapabilityKind::GeneratedEntity;
    let operations = entry
        .operations
        .iter()
        .filter(|member| admitted.contains(&member.capability_id))
        .map(|member| {
            json!({
                "id": member.capability_id.as_str(),
                "operation": member.operation_name,
                "shape": member.operation_shape,
                "description": member.description,
                "resultDescription": member.result_description,
                "resultRecordCost": member.result_record_cost,
                "risk": member.risk,
                "approval": member.approval,
                "contract": member.contract_fingerprint,
            })
        })
        .collect::<Vec<_>>();
    hash_json(&json!({
        "version": 1,
        "id": entry.id.as_str(),
        "kind": entry.kind,
        "name": entry.name,
        "description": entry.description,
        "namespace": entry.namespace,
        "entity": entry.entity_name,
        "operation": entry.operation_name,
        "shape": entry.operation_shape,
        "scalarFields": entry.scalar_fields,
        "relationships": entry.relationships,
        "aggregates": entry.aggregate_features,
        "resultClassification": entry.result_classification,
        // An entity's own risk, result summaries and contract combine all
        // of its roots, hidden ones included; its admitted roots stand in.
        "resultDescription": (!entity).then_some(&entry.result_description),
        "resultRecordCost": (!entity).then_some(entry.result_record_cost),
        "risk": (!entity).then_some(entry.risk),
        "approval": (!entity).then_some(entry.approval),
        "contract": (!entity).then_some(&entry.contract_fingerprint),
        "operations": operations,
    }))
}

fn invalid_operation() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_OPERATION_INVALID.to_owned())
}

fn malformed_broker_arguments() -> AiError {
    AiError::InvalidInput("broker arguments are invalid".to_owned())
}

/// Bounded authority-neutral planning contract for one loaded capability.
///
/// Holding a description proves that the exact current capability was loaded
/// under the current principal and current host policy at describe time. It is
/// not execution authority: [`AiCapabilityDiscoveryBroker::authorize_execution`]
/// runs again immediately before any resolver is reached.
#[derive(Clone, Debug)]
pub struct AiCapabilityDescription {
    loaded_reference: String,
    capability_id: AiToolId,
    capability_kind: AiCapabilityKind,
    capability_fingerprint: String,
    operations: Vec<AiCapabilityDescribedOperation>,
    contract: serde_json::Value,
}

impl AiCapabilityDescription {
    /// Opaque non-authoritative reference the model presents to execute.
    pub fn loaded_reference(&self) -> &str {
        &self.loaded_reference
    }

    /// Stable capability identifier that was loaded.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Capability family that was loaded.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact loaded capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Bounded model-visible planning contract.
    pub const fn contract(&self) -> &serde_json::Value {
        &self.contract
    }

    /// Operations of the description, in the order of the contract's
    /// `operations` list: every admitted operation of an entity capability,
    /// or the capability's own single operation.
    pub fn operations(&self) -> &[AiCapabilityDescribedOperation] {
        &self.operations
    }

    /// Attaches one signature summary to each operation, in
    /// [`Self::operations`] order, typically
    /// [`crate::AiCapabilitySignature::summary`].
    ///
    /// The members of each summary are merged into that operation of the
    /// contract. When the contract would exceed `maximum_bytes`, any
    /// `planSchema` member is dropped first; if it still does not fit, every
    /// signature is dropped and `signaturesAvailable` is `false`. Nothing is
    /// truncated.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the number of summaries
    /// differs from the number of operations, a summary is not an object, or
    /// even the contract without signatures exceeds `maximum_bytes`.
    pub fn with_operation_signatures(
        mut self,
        summaries: Vec<serde_json::Value>,
        maximum_bytes: u32,
    ) -> Result<Self, AiError> {
        let invalid =
            || AiError::InvalidConfiguration("capability planning contract is invalid".to_owned());
        if summaries.len() != self.operations.len() {
            return Err(invalid());
        }
        let base = self.contract.clone();
        let fits = |contract: &serde_json::Value| {
            serde_json::to_vec(contract)
                .is_ok_and(|encoded| encoded.len() <= maximum_bytes as usize)
        };
        let merge = |contract: &mut serde_json::Value, keep_plan_schema: bool| {
            let operations = contract
                .get_mut("operations")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or_else(invalid)?;
            if operations.len() != summaries.len() {
                return Err(invalid());
            }
            for (operation, summary) in operations.iter_mut().zip(&summaries) {
                let (Some(target), Some(source)) = (operation.as_object_mut(), summary.as_object())
                else {
                    return Err(invalid());
                };
                for (key, value) in source {
                    if key == "planSchema" && !keep_plan_schema {
                        continue;
                    }
                    if key != "operation" {
                        target.insert(key.clone(), value.clone());
                    }
                }
            }
            Ok(())
        };
        for keep_plan_schema in [true, false] {
            let mut contract = base.clone();
            merge(&mut contract, keep_plan_schema)?;
            if fits(&contract) {
                self.contract = contract;
                return Ok(self);
            }
        }
        let mut contract = base;
        if let Some(object) = contract.as_object_mut() {
            object.insert("signaturesAvailable".to_owned(), json!(false));
        }
        if !fits(&contract) {
            return Err(AiError::InvalidConfiguration(
                DESCRIPTION_SIGNATURES_BYTES_EXCEEDED.to_owned(),
            ));
        }
        self.contract = contract;
        Ok(self)
    }

    /// Attaches the exact compact plan schema of the loaded capability.
    ///
    /// The schema is the same closed provider-facing plan contract eager
    /// delivery would have sent, now delivered once for one capability instead
    /// of for the whole catalogue. An oversized schema is omitted rather than
    /// truncated, and the contract records that fact.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the contract can no
    /// longer be canonically serialized.
    pub fn with_plan_schema(
        mut self,
        plan_schema: serde_json::Value,
        maximum_bytes: u32,
    ) -> Result<Self, AiError> {
        {
            let Some(contract) = self.contract.as_object_mut() else {
                return Err(AiError::InvalidConfiguration(
                    "capability planning contract is invalid".to_owned(),
                ));
            };
            contract.insert("planSchema".to_owned(), plan_schema);
            contract.insert("planSchemaAvailable".to_owned(), json!(true));
        }
        let fits = serde_json::to_vec(&self.contract)
            .map(|encoded| encoded.len() <= maximum_bytes as usize)
            .unwrap_or(false);
        if fits {
            return Ok(self);
        }
        let contract = self
            .contract
            .as_object_mut()
            .expect("the planning contract was proven to be an object");
        contract.remove("planSchema");
        contract.insert("planSchemaAvailable".to_owned(), json!(false));
        if serde_json::to_vec(&self.contract)
            .map_or(true, |encoded| encoded.len() > maximum_bytes as usize)
        {
            return Err(AiError::InvalidConfiguration(
                DESCRIPTION_SIGNATURES_BYTES_EXCEEDED.to_owned(),
            ));
        }
        Ok(self)
    }

    /// Attaches the plan schema of the loaded capability with each repeated
    /// input type defined once under `planSchema.types`.
    ///
    /// The contract is the one [`Self::with_plan_schema`] would attach, in
    /// fewer bytes: a `{"$ref": "#/types/<Name>"}` stands for the named
    /// definition, and the execute arguments are unchanged. The same size
    /// bound and omission rule apply.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the contract can no
    /// longer be canonically serialized.
    pub fn with_shared_type_plan_schema(
        mut self,
        plan_schema: &AiSharedTypePlanSchema,
        maximum_bytes: u32,
    ) -> Result<Self, AiError> {
        if !plan_schema.types().is_empty()
            && let Some(contract) = self.contract.as_object_mut()
        {
            contract.insert(
                "planSchemaTypeReferences".to_owned(),
                json!(
                    "A {\"$ref\": \"#/types/<Name>\"} in planSchema stands for planSchema.types.<Name>."
                ),
            );
        }
        self.with_plan_schema(plan_schema.to_model_schema(), maximum_bytes)
    }

    /// Renders the normal describe metadata for the simple first-page
    /// operations only.
    fn for_inline_id_reads(mut self, catalog: &AiToolCatalog, maximum_bytes: u32) -> Option<Self> {
        let metadata = self.contract["operations"].as_array_mut()?;
        let mut list = Vec::new();
        let mut keyset = Vec::new();
        for (operation, metadata) in self.operations.into_iter().zip(std::mem::take(metadata)) {
            let shape = metadata["shape"].as_str()?;
            if !matches!(shape, "list" | "keyset_list") {
                continue;
            }
            let capability = catalog
                .exact_query_capability(
                    operation.capability_id(),
                    operation.capability_fingerprint(),
                )
                .ok()?;
            if shape == "list" {
                list.push((operation, metadata, capability));
            } else if capability.supports_continuation() {
                // An authorization scan shares the shape but has no
                // compiler-owned continuation contract.
                keyset.push((operation, metadata, capability));
            }
        }
        self.operations = Vec::new();
        let mut summaries = Vec::new();
        for roots in [list, keyset] {
            let Ok([(operation, operation_metadata, capability)]) = <[_; 1]>::try_from(roots)
            else {
                continue;
            };
            let Some(summary) = inline_id_read_summary(capability) else {
                continue;
            };
            self.operations.push(operation);
            metadata.push(operation_metadata);
            summaries.push(summary);
        }
        if summaries.is_empty() {
            return None;
        }
        let description = self
            .with_operation_signatures(summaries, maximum_bytes)
            .ok()?;
        (description.contract["signaturesAvailable"] != false).then_some(description)
    }

    /// Adds a compiler-checked example to ordinary describe for the single
    /// admitted generated aggregate, when it fits both metadata budgets.
    ///
    /// The caller must apply normal tool-result egress checks. The example
    /// grants no authority and execute must reauthorize its loaded operation.
    /// Returns whether it added the example.
    #[doc(hidden)]
    pub fn add_ungrouped_count_example(
        &mut self,
        catalog: &AiToolCatalog,
        maximum_describe_bytes: u32,
        maximum_model_output_bytes: usize,
    ) -> bool {
        let Some(metadata) = self.contract["operations"].as_array() else {
            return false;
        };
        let mut aggregates = metadata
            .iter()
            .enumerate()
            .filter(|(_, summary)| summary["shape"] == "aggregate");
        let Some((position, summary)) = aggregates.next() else {
            return false;
        };
        if aggregates.next().is_some()
            || !summary["signature"].is_string()
            || summary.get("ungroupedCount").is_some()
        {
            return false;
        }
        let Some(example) = self
            .operations
            .get(position)
            .filter(|operation| summary["operation"] == operation.operation_name())
            .and_then(|operation| ungrouped_count_example(operation, catalog))
        else {
            return false;
        };

        self.contract["operations"][position]["ungroupedCount"] = example;
        let maximum_bytes = (maximum_describe_bytes as usize).min(maximum_model_output_bytes);
        if serde_json::to_vec(&self.contract).is_ok_and(|encoded| encoded.len() <= maximum_bytes) {
            return true;
        }
        // Preserve the ordinary signatures and type pages on a budget miss.
        self.contract["operations"][position]
            .as_object_mut()
            .expect("the aggregate summary was just enriched")
            .remove("ungroupedCount");
        false
    }

    /// Consumes the description and returns the one bounded model result.
    pub fn into_model_result(self) -> serde_json::Value {
        self.contract
    }
}

/// Authorized broker execution of one exact previously loaded capability.
///
/// Construction proves that the loaded binding is unexpired, still bound to
/// this run/attempt/lease/provider session, still matches the current index,
/// and still passes current host policy. Ordinary resolver authorization is
/// still applied by [`crate::AiRuntime::execute_query_capability`].
///
/// Its `Debug` output redacts the server-held cursor of a continued page.
#[derive(Clone)]
pub struct AiCapabilityExecution {
    capability_id: AiToolId,
    capability_kind: AiCapabilityKind,
    capability_fingerprint: String,
    /// Model-facing contract of the resolved root.
    contract_fingerprint: String,
    audit_reference: String,
    plan: serde_json::Value,
    operation_name: String,
    loaded_expires_at: OffsetDateTime,
    /// Budget of the continuation chain this execution belongs to, created
    /// with the first page; `None` for a reviewed static tool.
    chain: Option<ContinuationChain>,
    /// Server-held state of a continued page.
    continued: Option<ContinuedPage>,
}

impl std::fmt::Debug for AiCapabilityExecution {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCapabilityExecution")
            .field("capability_id", &self.capability_id)
            .field("capability_kind", &self.capability_kind)
            .field("capability_fingerprint", &self.capability_fingerprint)
            .field("audit_reference", &self.audit_reference)
            .field("plan", &self.plan)
            .field("operation_name", &self.operation_name)
            .field("loaded_expires_at", &self.loaded_expires_at)
            .field(
                "continued",
                &self
                    .continued
                    .as_ref()
                    .map(|continued| (REDACTED_CURSOR, continued.page)),
            )
            .finish()
    }
}

/// One model-facing continuation handle of a continued result.
///
/// The handle is an opaque random reference to server-held state in one
/// [`AiCapabilityBrokerSession`]: the exact query of the first page and the
/// resolver cursor of the next one. It carries no cursor, plan or identity
/// and grants nothing by itself. Each continued page rehydrates the
/// principal, re-proves the loaded binding against the current index and
/// host policy, and runs through ordinary resolver authorization and row
/// policy, exactly as a first page does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityContinuation {
    handle: String,
    expires_in_seconds: i64,
}

impl AiCapabilityContinuation {
    /// Opaque handle the model passes back as `continuation`.
    pub fn handle(&self) -> &str {
        &self.handle
    }

    /// Seconds until the handle and its loaded binding expire.
    pub const fn expires_in_seconds(&self) -> i64 {
        self.expires_in_seconds
    }

    /// Model-facing value of this continuation.
    pub fn to_model_value(&self) -> serde_json::Value {
        json!({
            "handle": self.handle,
            "expiresInSeconds": self.expires_in_seconds,
        })
    }
}

impl AiCapabilityExecution {
    /// Exact capability to execute.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Capability family to execute: a generated query, or a reviewed static
    /// tool the run admitted to the broker.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact capability fingerprint proven at load and re-proven at execution.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Opaque non-authoritative audit reference of the loaded binding.
    pub fn audit_reference(&self) -> &str {
        &self.audit_reference
    }

    /// Closed compact plan handed to the authoritative capability compiler.
    ///
    /// For a reviewed static tool this is the tool's argument object, which
    /// the registered argument schema validates before the resolver runs.
    pub const fn plan(&self) -> &serde_json::Value {
        &self.plan
    }

    /// Consumes the execution and returns the closed compact plan, or the
    /// argument object of a reviewed static tool.
    pub fn into_plan(self) -> serde_json::Value {
        self.plan
    }

    /// Public name of the executed root.
    pub fn operation_name(&self) -> &str {
        &self.operation_name
    }

    /// Server-held keyset cursor of the page this execution continues, or
    /// `None` for a first page.
    ///
    /// The cursor is resolver state and must never reach the model. Pass it
    /// to [`crate::AiRuntime::execute_query_capability_page`].
    pub fn continuation_cursor(&self) -> Option<&str> {
        self.continued
            .as_ref()
            .map(|continued| continued.cursor.as_str())
    }

    /// Whether [`AiCapabilityDiscoveryBroker::continuation_admission`]
    /// refused this continued page before it reached the executor.
    pub fn continuation_refused(&self) -> bool {
        self.continued.as_ref().is_some_and(|continued| {
            continued
                .released
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }

    /// One-based page number of this execution in its continuation chain.
    pub fn page_number(&self) -> u16 {
        self.continued
            .as_ref()
            .map_or(1, |continued| continued.page)
    }

    /// Whether this execution resolves a consequential capability: a
    /// generated mutation.
    ///
    /// A consequential resolution is never executed by the broker. The
    /// classified coordinator classifies and rule-checks the resolved
    /// capability, then requests approval or runs it exactly as it would the
    /// direct definition. Every other coordinator refuses it.
    pub const fn is_consequential(&self) -> bool {
        matches!(self.capability_kind, AiCapabilityKind::GeneratedMutation)
    }

    /// Whether this execution resolves a generated subscription: a durable
    /// wait.
    ///
    /// A subscription resolution is never executed by the broker. Only
    /// [`crate::OrmAiSubscriptionWaitService::register_wait`] turns it into
    /// a wait, after classifying the resolved subscription by its own
    /// fingerprint. Both coordinators' read paths refuse it.
    pub const fn is_subscription_wait(&self) -> bool {
        matches!(
            self.capability_kind,
            AiCapabilityKind::GeneratedSubscription
        )
    }
}

fn candidate_value(candidate: &crate::AiCapabilitySearchCandidate) -> serde_json::Value {
    let mut value = json!({
        "capabilityId": candidate.id.as_str(),
        "kind": candidate.kind,
        "name": candidate.name,
        "description": candidate.description,
        "namespace": candidate.namespace,
        "entity": candidate.entity_name,
        "operation": candidate.operation_name,
        "shape": candidate.operation_shape,
    });
    if !candidate.operations.is_empty()
        && let Some(object) = value.as_object_mut()
    {
        object.remove("operation");
        object.insert(
            "operations".to_owned(),
            candidate
                .operations
                .iter()
                .map(|operation| {
                    json!({"operation": operation.operation_name, "shape": operation.operation_shape})
                })
                .collect(),
        );
    }
    value
}

/// Model-facing effect of executing one described generated mutation:
/// `automatic`, or `approval_required` when nothing runs until a person
/// approves the exact request. A generated subscription's effect is `wait`:
/// execute parks the run until one bounded outcome. Reads carry no effect.
fn capability_effect(entry: &AiCapabilityIndexEntry) -> Option<&'static str> {
    match (entry.kind, entry.approval) {
        (AiCapabilityKind::GeneratedMutation, AiApprovalRule::None) => Some("automatic"),
        (AiCapabilityKind::GeneratedMutation, _) => Some("approval_required"),
        (AiCapabilityKind::GeneratedSubscription, _) => Some("wait"),
        _ => None,
    }
}

/// Model-facing usage note of every broker version 3 description.
const DESCRIBE_USAGE: &str = "Each operation has a typed signature. Expand a named type from inputTypes, select or select.<path> with graphql_capabilities_describe_type (loadedReference, operation, type). Execute with loadedReference, operation, arguments as dotted leaf paths (for example where.status.eq) and selections as dotted scalar paths. For an ungrouped COUNT on an aggregate operation, omit the grouping argument and use no selections. An operation marked continuation returns a continuation handle while more rows exist; execute again with loadedReference, operation and continuation only to read the next page.";

fn planning_contract(
    entry: &AiCapabilityIndexEntry,
    loaded: &AiLoadedCapabilityBinding,
    loaded_reference: &str,
    expires_in_seconds: i64,
) -> serde_json::Value {
    // Entity-level shapes and bounds count only the roots this principal
    // may use, never a denied one.
    let admitted = loaded
        .operations
        .iter()
        .map(|operation| operation.capability_id.clone())
        .collect::<BTreeSet<_>>();
    let operations = if entry.kind == AiCapabilityKind::GeneratedEntity {
        loaded
            .operations
            .iter()
            .filter_map(|operation| {
                let member = entry
                    .operations
                    .iter()
                    .find(|member| member.capability_id == operation.capability_id)?;
                Some(json!({
                    "operation": member.operation_name,
                    "shape": member.operation_shape,
                    "description": member.description,
                    "resultRecordCost": member.result_record_cost,
                }))
            })
            .collect::<Vec<_>>()
    } else {
        vec![json!({
            "operation": entry.operation_name,
            "shape": entry.operation_shape,
            "description": entry.description,
            "resultRecordCost": entry.result_record_cost,
        })]
    };
    let mut contract = json!({
        "version": AI_CAPABILITY_BROKER_VERSION,
        "loadedReference": loaded_reference,
        "expiresInSeconds": expires_in_seconds,
        "capabilityId": entry.id.as_str(),
        "kind": entry.kind,
        "name": entry.name,
        "description": entry.description,
        "namespace": entry.namespace,
        "entity": entry.entity_name,
        "resultClassification": entry.result_classification,
        "resultDescription": entry.admitted_result_description(&admitted),
        "resultRecordCost": entry.admitted_result_record_cost(&admitted),
        "risk": entry.risk,
        "approval": entry.approval,
        "aggregates": entry.aggregate_features,
        "usage": DESCRIBE_USAGE,
        "operations": operations,
    });
    if let (Some(effect), Some(object)) = (capability_effect(entry), contract.as_object_mut()) {
        object.insert("effect".to_owned(), json!(effect));
    }
    contract
}

/// One operation of a described capability: the exact root whose signature
/// the host attaches to the description.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityDescribedOperation {
    operation_name: String,
    capability_id: AiToolId,
    capability_kind: AiCapabilityKind,
    capability_fingerprint: String,
}

impl AiCapabilityDescribedOperation {
    /// Public operation name the model passes as `operation`.
    pub fn operation_name(&self) -> &str {
        &self.operation_name
    }

    /// Exact root capability of this operation.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Family of the root: a generated query, or a brokered static tool.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact root capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }
}

// Prove the advertised ID read fits the exact registered compiler contract
// without supplying filters, relationship selections or cursors.
fn inline_id_read_summary(capability: &AiGraphqlQueryCapability) -> Option<serde_json::Value> {
    let mut summary = capability.capability_signature().ok()?.summary();
    let mut ids = summary["select"]
        .as_str()?
        .split(", ")
        .filter(|path| path.eq_ignore_ascii_case("id"));
    let id = ids.next()?;
    if ids.next().is_some() || !summary["maximumItems"].is_object() {
        return None;
    }
    let recipe = json!({"selections": [id], "maximumItems": 1});
    let mut plan = recipe.clone();
    plan["arguments"] = json!({});
    plan["relationshipArguments"] = json!({});
    plan["relationshipMaximumItems"] = json!({});
    if capability.supports_continuation() {
        capability.compile_compact_page(plan, None).ok()?;
        summary["continuation"] = json!(true);
    } else {
        capability.compile_compact(plan).ok()?;
    }
    summary["idRead"] = recipe;
    Some(summary)
}

// Resolve the exact public spelling in the registered, export-filtered
// schema. The same dotted path parser and compiler are used by execute.
fn ungrouped_count_example(
    operation: &AiCapabilityDescribedOperation,
    catalog: &AiToolCatalog,
) -> Option<serde_json::Value> {
    use serde_json::Value;

    fn member<'a>(properties: &'a Value, key: &str) -> Option<(&'a str, &'a Value)> {
        let mut matches = properties
            .as_object()?
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(key));
        let (name, schema) = matches.next()?;
        matches.next().is_none().then_some((name.as_str(), schema))
    }

    if operation.capability_kind() != AiCapabilityKind::GeneratedQuery {
        return None;
    }
    let capability = catalog
        .exact_query_capability(
            operation.capability_id(),
            operation.capability_fingerprint(),
        )
        .ok()?;
    if !capability.is_aggregate() {
        return None;
    }

    let (metrics_name, metrics) = member(
        capability
            .compact_argument_schema()
            .pointer("/properties/arguments/properties")?,
        "metrics",
    )?;
    let (operator_name, operator) = member(metrics.pointer("/items/properties")?, "operator")?;
    let count = operator["enum"]
        .as_array()?
        .iter()
        .find(|value| **value == "COUNT")?;
    let path = format!("{metrics_name}.0.{operator_name}");
    let mut arguments = json!({});
    insert_broker_argument(&mut arguments, &path, count.clone(), &mut BTreeSet::new()).ok()?;
    catalog
        .compile_query_capability(
            capability.id(),
            capability.fingerprint(),
            json!({
                "arguments": arguments,
                "selections": [],
                "maximumItems": 1,
                "relationshipArguments": {},
                "relationshipMaximumItems": {},
            }),
        )
        .ok()?;
    Some(json!({
        "arguments": [{"name": path, "value": count}],
        "selections": [],
        "maximumItems": 1,
    }))
}

/// Authorized `describe_type` request: one named type of one loaded
/// operation's signature.
///
/// Construction proves the loaded reference belongs to this run and the
/// capability and operation still pass current fingerprint and host-policy
/// checks. The host renders the page from the registered capability with
/// [`crate::AiCapabilitySignature::describe_type`].
#[derive(Clone, Debug)]
pub struct AiCapabilityTypeRequest {
    operation: AiCapabilityDescribedOperation,
    type_name: String,
    offset: u32,
    limit: u16,
    maximum_bytes: u32,
    /// Index descriptions of the capability's top-level scalar fields and
    /// relationships, added to the root selection page.
    field_descriptions: BTreeMap<String, String>,
}

impl AiCapabilityTypeRequest {
    /// Exact root operation the type belongs to.
    pub const fn operation(&self) -> &AiCapabilityDescribedOperation {
        &self.operation
    }

    /// Requested type name.
    pub fn type_name(&self) -> &str {
        &self.type_name
    }

    /// First field or value of the requested page.
    pub const fn offset(&self) -> u32 {
        self.offset
    }

    /// Maximum fields or values in the requested page.
    pub const fn limit(&self) -> u16 {
        self.limit
    }

    /// Renders the page from the operation's signature.
    ///
    /// The root selection page also carries each top-level field's
    /// model-safe index description.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_TYPE_UNKNOWN`] when the signature defines no such type,
    /// or a bounded retry error when the serialized page exceeds the session limit.
    pub fn render(
        &self,
        signature: &crate::AiCapabilitySignature,
    ) -> Result<serde_json::Value, AiError> {
        let mut page = signature
            .describe_type(&self.type_name, self.offset, self.limit)
            .ok_or_else(|| AiError::InvalidInput(AI_CAPABILITY_TYPE_UNKNOWN.to_owned()))?;
        if self.type_name == crate::AI_CAPABILITY_SELECTION_TYPE
            && let Some(fields) = page
                .get_mut("fields")
                .and_then(serde_json::Value::as_array_mut)
        {
            for field in fields {
                let description = field
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|name| self.field_descriptions.get(name))
                    .filter(|description| !description.is_empty())
                    .cloned();
                if let (Some(object), Some(description)) = (field.as_object_mut(), description) {
                    object.insert("description".to_owned(), json!(description));
                }
            }
        }
        if let Some(object) = page.as_object_mut() {
            object.insert("operation".to_owned(), json!(self.operation.operation_name));
        }
        bound_metadata(&page, self.maximum_bytes as usize, TYPE_PAGE_BYTES_EXCEEDED)?;
        Ok(page)
    }
}

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.discover` call.
    ///
    /// The result is bounded authority-neutral generated-query metadata: it contains no
    /// argument schema, GraphQL document, target, resolver, or credential, and
    /// it grants no load or execution authority. It covers generated reads,
    /// the reviewed static tools this run brokers and, only when the session
    /// brokers mutations and the classified coordinator's bound rules admit
    /// them ([`AiCapabilityBrokerSession::with_brokered_mutations`]),
    /// generated mutations, and, only when the session brokers subscriptions
    /// ([`AiCapabilityBrokerSession::with_brokered_subscriptions`]),
    /// generated subscriptions of an index compiled in process. Every
    /// returned candidate has already passed current host policy for the
    /// current principal.
    ///
    /// The result carries no index or entry fingerprint: those hash entries
    /// host policy may hide from this principal. Each candidate instead has a
    /// fresh opaque `candidateReference` that describe accepts only from the
    /// run it was issued to.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed broker arguments or a response
    /// above the session byte cap, and
    /// fails closed on rehydration, index, or policy failure.
    pub async fn dispatch_discover(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let (value, issued) = self
            .prepare_discovery(
                principal_reference,
                run,
                session,
                arguments,
                session.limits().maximum_describe_bytes as usize,
            )
            .await?;
        self.publish_discovery(session, issued);
        Ok(value)
    }

    async fn prepare_discovery(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: usize,
    ) -> Result<(serde_json::Value, IssuedSearch), AiError> {
        let parsed: BrokerDiscoverArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let brokers_static = !session.brokered_static_tools.is_empty();
        // Generated reads are entity capabilities plus any root without an
        // entity. Without brokered static tools the search covers only
        // those; with them, an unfiltered search covers both families.
        let admit: fn(
            &AiCapabilityBrokerSession,
            &AiCapabilityIndex,
            &AiCapabilityIndexEntry,
        ) -> bool = match parsed.kind {
            Some(AiCapabilityKind::GeneratedQuery) => |_, _, entry| {
                matches!(
                    entry.kind,
                    AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery
                )
            },
            Some(AiCapabilityKind::GeneratedEntity) => {
                |_, _, entry| entry.kind == AiCapabilityKind::GeneratedEntity
            }
            Some(AiCapabilityKind::ReviewedStatic) if brokers_static => {
                |session, _, entry| session.brokers_static_entry(entry)
            }
            Some(AiCapabilityKind::GeneratedMutation) if session.brokers_mutations() => {
                AiCapabilityBrokerSession::brokers_mutation_entry
            }
            Some(AiCapabilityKind::GeneratedSubscription) if session.brokers_subscriptions() => {
                AiCapabilityBrokerSession::brokers_subscription_entry
            }
            Some(_) => return Err(malformed_broker_arguments()),
            None => AiCapabilityBrokerSession::brokers_entry,
        };
        let query = AiCapabilitySearchQuery {
            text: parsed.text,
            namespace: parsed.namespace,
            kind: None,
            entity_or_operation: parsed.entity_or_class,
            maximum_results: parsed.maximum_results,
        };
        let (result, visible) = self
            .search_admitted(principal_reference, run, &query, false, |index, entry| {
                admit(session, index, entry)
            })
            .await?;
        // Each candidate carries a fresh opaque reference bound to this
        // principal and run, and to this exact snapshot. The index-set and
        // entry fingerprints hash entries host policy hides from this
        // principal, so they stay server-side.
        let fence = candidate_reference_fence(principal_reference, run);
        let references = result
            .candidates
            .iter()
            .zip(visible)
            .map(|(candidate, visible)| CandidateReference::issue(candidate, visible))
            .collect::<Vec<_>>();
        let value = json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "candidates": result
                .candidates
                .iter()
                .zip(&references)
                .map(|(candidate, reference)| fixed_candidate_value(candidate, reference, true))
                .collect::<Vec<_>>(),
        });
        bound_metadata(&value, maximum_bytes, DISCOVERY_BYTES_EXCEEDED)?;
        Ok((
            value,
            IssuedSearch {
                fence,
                search: Arc::new(result),
                references,
            },
        ))
    }

    fn publish_discovery(&self, session: &AiCapabilityBrokerSession, issued: IssuedSearch) {
        self.cache_discovery(&issued);
        session.record_search(issued);
    }

    /// Dispatches fixed-broker discovery with the registered query catalog.
    ///
    /// If the session opts in with
    /// [`AiCapabilityBrokerSession::with_scoped_discovery_descriptions`],
    /// discovery can attach an `inlineDescription` to one explicitly scoped
    /// entity candidate. It describes unambiguous list and continuable
    /// keyset ID reads. The complete response must fit both 8 KiB and
    /// `maximum_output_bytes`; the description also fits the session's
    /// describe bound. Otherwise callers can use ordinary describe.
    ///
    /// An attached `loadedReference` is a genuine run-bound describe
    /// reference. Execution still checks the current principal, current
    /// capability and host policy, and ordinary resolver authorization.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::dispatch_discover`].
    pub async fn dispatch_discover_with_catalog(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        catalog: &AiToolCatalog,
        maximum_output_bytes: usize,
    ) -> Result<serde_json::Value, AiError> {
        const MAXIMUM_INLINE_DISCOVERY_BYTES: usize = 8 * 1024;
        let bound;
        let broker = if self.active_targets.is_some() && self.active_capability_targets.is_none() {
            bound = self.clone().with_active_tool_catalog(catalog);
            &bound
        } else {
            self
        };
        let maximum_bytes =
            maximum_output_bytes.min(session.limits().maximum_describe_bytes as usize);
        let (mut result, issued) = broker
            .prepare_discovery(principal_reference, run, session, arguments, maximum_bytes)
            .await?;
        let mut inline_loaded = None;
        if session.scoped_discovery_descriptions
            && !session.uses_inline_describe_schema()
            && arguments["kind"] == "generated_entity"
            && arguments["maximumResults"]
                .as_u64()
                .is_some_and(|limit| limit >= 2)
            && let (Some(namespace), Some(entity)) = (
                arguments["namespace"].as_str(),
                arguments["entityOrClass"].as_str(),
            )
            && let ([candidate], [reference]) = (
                issued.search.candidates.as_slice(),
                issued.references.as_slice(),
            )
            && candidate.namespace == namespace
            && candidate.entity_name.as_deref() == Some(entity)
            && let Ok((description, mut loaded)) = broker
                .describe_candidate(
                    principal_reference,
                    run,
                    session,
                    candidate,
                    &reference.visible_fingerprint,
                )
                .await
            && let Some(description) =
                description.for_inline_id_reads(catalog, maximum_bytes as u32)
        {
            loaded.operations.retain(|operation| {
                description
                    .operations()
                    .iter()
                    .any(|described| described.capability_id() == &operation.capability_id)
            });
            loaded.described_roots_only = true;
            let candidate = result["candidates"][0]
                .as_object_mut()
                .expect("candidate is an object");
            candidate.insert(
                "inlineDescription".to_owned(),
                description.into_model_result(),
            );
            let limit = maximum_bytes.min(MAXIMUM_INLINE_DISCOVERY_BYTES);
            if serde_json::to_vec(&result).is_ok_and(|bytes| bytes.len() <= limit) {
                inline_loaded = Some(loaded);
            } else {
                result["candidates"][0]
                    .as_object_mut()
                    .expect("candidate is an object")
                    .remove("inlineDescription");
            }
        }
        self.publish_discovery(session, issued);
        if let Some(loaded) = inline_loaded {
            session.record_loaded(loaded, false);
        }
        Ok(result)
    }

    /// Dispatches one frozen `graphql.capabilities.browse` call.
    ///
    /// Browsing lists the current top-level capabilities by hierarchy:
    /// `namespaces` lists the logical namespaces, `capabilities` the
    /// capabilities of one namespace (optionally of one entity), and
    /// `operations` the operations of one entity capability. It covers the
    /// capabilities discovery covers: generated reads and the reviewed static
    /// tools this run brokers.
    ///
    /// Host policy decides every listed entry, with each entity's grouped
    /// roots, in one batch before anything is counted or paged, exactly as
    /// for discovery: a namespace, capability or operation appears only when
    /// current policy admits it, and an entity only with its admitted roots.
    /// Policy is decided in batches bounded by
    /// [`Self::with_maximum_discovery_authorizations`], and browsing stops
    /// once the requested page is decided, so hidden entries change how much
    /// policy work is done, never the response. Listed capabilities are
    /// retained, with their references, like discovery candidates. Each
    /// operation also has its own capability ID and reference for a
    /// single-operation description. Describe reapplies current policy.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments or
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`], and fails closed on
    /// rehydration, index, or policy failure.
    pub async fn dispatch_browse(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        self.dispatch_bounded_browse(
            principal_reference,
            run,
            session,
            arguments,
            session.limits().maximum_describe_bytes as usize,
        )
        .await
    }

    pub(crate) async fn dispatch_bounded_browse(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: usize,
    ) -> Result<serde_json::Value, AiError> {
        let parsed: BrokerBrowseArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let (namespace, entity) = match parsed.level {
            BrowseLevel::Namespaces if parsed.namespace.is_none() && parsed.entity.is_none() => {
                (None, None)
            }
            BrowseLevel::Capabilities if parsed.namespace.is_some() => {
                (parsed.namespace.as_deref(), parsed.entity.as_deref())
            }
            BrowseLevel::Operations if parsed.namespace.is_some() && parsed.entity.is_some() => {
                (parsed.namespace.as_deref(), parsed.entity.as_deref())
            }
            _ => return Err(malformed_broker_arguments()),
        };
        let offset = parsed.offset.unwrap_or(0);
        let limit = parsed.limit.unwrap_or(AI_CAPABILITY_BROWSE_PAGE_MAXIMUM);
        if [namespace, entity]
            .into_iter()
            .flatten()
            .any(|name| !valid_browse_name(name))
            || offset > AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET
            || !(1..=AI_CAPABILITY_BROWSE_PAGE_MAXIMUM).contains(&limit)
        {
            return Err(malformed_broker_arguments());
        }
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        let mut listed = indexes.browse_matches(namespace, entity)?;
        listed.retain(|candidate| {
            let entry = candidate.entry();
            match parsed.level {
                // Operations belong to an entity capability alone.
                BrowseLevel::Operations => entry.kind == AiCapabilityKind::GeneratedEntity,
                _ => session.brokers_entry(candidate.index(), entry),
            }
        });
        // Policy decides the listed entries in order, in batches of at most
        // `batch_size` decisions, and stops once the requested page is
        // decided: the first `offset + limit + 1` admitted results. What is
        // returned is therefore exactly the admitted prefix, whatever hidden
        // entries the listing holds. Hidden entries change only how much
        // policy work is done, never the response.
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let wanted = start.saturating_add(usize::from(limit)).saturating_add(1);
        let batch_size = self.policy_batch_size();
        let mut kept = Vec::new();
        let mut found_namespaces = BTreeSet::<&str>::new();
        let mut position = 0;
        loop {
            let decided = match parsed.level {
                BrowseLevel::Namespaces => found_namespaces.len() >= wanted,
                BrowseLevel::Capabilities => kept.len() >= wanted,
                // Two admitted entities of one name are ambiguous.
                BrowseLevel::Operations => kept.len() >= 2,
            };
            if decided || position >= listed.len() {
                break;
            }
            let mut chunk = Vec::new();
            let mut decisions = 0_usize;
            while let Some(candidate) = listed.get(position) {
                // A namespace already listed needs no further decisions.
                if parsed.level == BrowseLevel::Namespaces
                    && found_namespaces.contains(candidate.entry().namespace.as_str())
                {
                    position += 1;
                    continue;
                }
                let size = 1 + candidate.entry().operations.len();
                if !chunk.is_empty() && decisions + size > batch_size {
                    break;
                }
                chunk.push(*candidate);
                decisions += size;
                position += 1;
            }
            if chunk.is_empty() {
                break;
            }
            for admitted in
                Box::pin(self.admit_matches(&principal, run, &chunk, false, decisions)).await?
            {
                if parsed.level == BrowseLevel::Namespaces {
                    found_namespaces.insert(admitted.0.entry().namespace.as_str());
                }
                kept.push(admitted);
            }
        }
        let page = |total: usize| {
            let end = start.saturating_add(usize::from(limit)).min(total);
            let next = (end < total).then_some(end);
            (start.min(total)..end, next)
        };
        let mut value = empty_browse_page(parsed.level);
        let object = value
            .as_object_mut()
            .ok_or_else(|| AiError::InvalidConfiguration("browse result is invalid".to_owned()))?;
        // Listed capabilities carry an opaque per-run reference in place of
        // their entry fingerprint; describe resolves it server-side, only
        // for the same principal and run.
        let fence = candidate_reference_fence(principal_reference, run);
        let mut references = Vec::new();
        let mut reference_for = |candidate: &crate::AiCapabilitySearchCandidate,
                                 entry: &AiCapabilityIndexEntry,
                                 admitted: &BTreeSet<AiToolId>| {
            let reference =
                CandidateReference::issue(candidate, visible_fingerprint(entry, admitted));
            references.push(reference.clone());
            reference
        };
        let mut retained = Vec::new();
        match parsed.level {
            BrowseLevel::Namespaces => {
                // Listed in namespace order: each namespace with at least one
                // admitted capability, without a count, which would need
                // every entry decided.
                let namespaces = found_namespaces.into_iter().collect::<Vec<_>>();
                let (range, next) = page(namespaces.len());
                object.insert("nextOffset".to_owned(), json!(next));
                object.insert(
                    "namespaces".to_owned(),
                    namespaces[range]
                        .iter()
                        .map(|namespace| json!({"namespace": namespace}))
                        .collect(),
                );
            }
            BrowseLevel::Capabilities => {
                let (range, next) = page(kept.len());
                let mut items = Vec::new();
                for (candidate, admitted) in &kept[range] {
                    let summary = candidate.admitted_candidate(admitted);
                    items.push(fixed_candidate_value(
                        &summary,
                        &reference_for(&summary, candidate.entry(), admitted),
                        true,
                    ));
                    retained.push(summary);
                }
                object.insert("nextOffset".to_owned(), json!(next));
                object.insert("capabilities".to_owned(), items.into());
            }
            BrowseLevel::Operations => {
                let (candidate, admitted) = match kept.as_slice() {
                    // An unknown entity and one policy denies look the same.
                    [] => {
                        bound_metadata(&value, maximum_bytes, BROWSE_BYTES_EXCEEDED)?;
                        session.record_browse(None);
                        return Ok(value);
                    }
                    [only] => only,
                    _ => return Err(malformed_broker_arguments()),
                };
                let operations = candidate
                    .iter_grouped_roots()
                    .filter(|root| admitted.contains(&root.entry().id))
                    .collect::<Vec<_>>();
                let (range, next) = page(operations.len());
                let summary = candidate.admitted_candidate(admitted);
                // The header carries no operation list: the page below is
                // the only one, and it honours the requested limit.
                object.insert(
                    "capability".to_owned(),
                    fixed_candidate_value(
                        &summary,
                        &reference_for(&summary, candidate.entry(), admitted),
                        false,
                    ),
                );
                retained.push(summary);
                object.insert("nextOffset".to_owned(), json!(next));
                object.insert(
                    "operations".to_owned(),
                    operations[range]
                        .iter()
                        .map(|root| {
                            let root_summary = root.candidate();
                            let root = root.entry();
                            let reference = reference_for(&root_summary, root, &BTreeSet::new());
                            retained.push(root_summary);
                            json!({
                                "operation": root.operation_name,
                                "shape": root.operation_shape,
                                "description": root.description,
                                "resultDescription": root.result_description,
                                "capabilityId": root.id,
                                "candidateReference": reference.reference,
                            })
                        })
                        .collect(),
                );
            }
        }
        bound_metadata(&value, maximum_bytes, BROWSE_BYTES_EXCEEDED)?;
        let issued = (!retained.is_empty()).then(|| IssuedSearch {
            fence,
            search: Arc::new(AiCapabilityIndexSetSearchResult {
                index_set_fingerprint: indexes.fingerprint().to_owned(),
                candidates: retained,
            }),
            references,
        });
        session.record_browse(issued);
        Ok(value)
    }

    /// Dispatches client-deferred discovery and atomically loads exactly the
    /// generated-query candidates returned for the next continuation.
    ///
    /// Unlike the fixed broker, client-deferred delivery does not expose a
    /// separate describe operation. The returned candidate set is therefore
    /// constrained to generated reads, capped by the deferred-definition
    /// limit, freshly loaded under current authority, and installed verbatim
    /// by the coordinator after the durable discovery outcome commits.
    pub(crate) async fn dispatch_client_deferred_discover(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: usize,
    ) -> Result<serde_json::Value, AiError> {
        let parsed: BrokerDiscoverArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if parsed
            .kind
            .is_some_and(|kind| kind != AiCapabilityKind::GeneratedQuery)
            || parsed.maximum_results > session.limits().maximum_deferred_definitions
        {
            return Err(malformed_broker_arguments());
        }
        let query = AiCapabilitySearchQuery {
            text: parsed.text,
            namespace: parsed.namespace,
            kind: Some(AiCapabilityKind::GeneratedQuery),
            entity_or_operation: parsed.entity_or_class,
            maximum_results: parsed.maximum_results,
        };
        // Client-deferred delivery installs one exact definition per root,
        // so it ranks roots: an entity's roots stand in for the entity.
        let (result, _) = self
            .search_admitted(principal_reference, run, &query, true, |_, _| true)
            .await?;
        if result.candidates.len() > usize::from(session.limits().maximum_deferred_definitions) {
            return Err(AiError::InvalidConfiguration(
                "deferred discovery exceeded its exact definition bound".to_owned(),
            ));
        }
        // Client-deferred delivery keeps its version 2 response: its
        // definition, session binding and disclosure contract are unchanged
        // by broker version 3.
        let value = json!({
            "version": AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION,
            "indexFingerprint": result.index_set_fingerprint,
            "candidates": result
                .candidates
                .iter()
                .map(|candidate| {
                    let mut value = candidate_value(candidate);
                    if let Some(object) = value.as_object_mut() {
                        object.insert(
                            "candidateFingerprint".to_owned(),
                            json!(candidate.entry_fingerprint),
                        );
                    }
                    value
                })
                .collect::<Vec<_>>(),
        });
        bound_metadata(&value, maximum_bytes, DISCOVERY_BYTES_EXCEEDED)?;
        let mut loaded = Vec::with_capacity(result.candidates.len());
        for candidate in &result.candidates {
            let binding = self
                .load(principal_reference, run, &result, &candidate.id)
                .await?;
            loaded.push((binding.audit_reference(), binding));
        }
        session.record_deferred_search(result, loaded);
        Ok(value)
    }

    /// Dispatches one frozen `graphql.capabilities.describe` call.
    ///
    /// The model names the candidate by the opaque `candidateReference` a
    /// discover or browse call of this run returned. The reference resolves
    /// only for the principal reference, AI session, run, attempt and
    /// provider session it was issued to, from this session or, when enabled,
    /// the unexpired discovery cache, and only against the exact search
    /// snapshot it was issued with, while that search is retained. An unknown
    /// identifier, an unknown or evicted reference, one issued to another run
    /// and an earlier contract's `candidateFingerprint` are all reported as
    /// one bounded retryable [`AI_CAPABILITY_SELECTION_STALE`], so describe
    /// cannot be used to probe for capabilities the current principal cannot
    /// see.
    ///
    /// A held candidate whose server-side fingerprints have moved is loaded
    /// from the current index under current policy. When what this principal
    /// is shown of it is unchanged, the change lies only in state it cannot
    /// see and the description is returned; otherwise the call is the
    /// distinct retryable [`AI_CAPABILITY_STALE`], telling the model to
    /// discover and describe again.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, an unheld
    /// selection ([`AI_CAPABILITY_SELECTION_STALE`]) or a drifted one
    /// ([`AI_CAPABILITY_STALE`]), and [`AiError::Forbidden`] when current host
    /// policy no longer permits the exact candidate.
    pub async fn dispatch_describe(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityDescription, AiError> {
        self.dispatch_rendered_describe(principal_reference, run, session, arguments, Ok)
            .await
    }

    pub(crate) async fn dispatch_rendered_describe<T>(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        render: impl FnOnce(AiCapabilityDescription) -> Result<T, AiError>,
    ) -> Result<T, AiError> {
        // Earlier broker contracts named a discover candidate by its entry
        // fingerprint. A replayed call holds no selection, whatever the value
        // of that member or any other: it is answered before the arguments
        // are parsed, and the model discovers again.
        if arguments
            .as_object()
            .is_some_and(|object| object.contains_key("candidateFingerprint"))
        {
            return Err(stale_selection());
        }
        let parsed: BrokerDescribeArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let (description, loaded) = self
            .prepare_description(principal_reference, run, session, parsed)
            .await?;
        let output = render(description)?;
        session.record_loaded(loaded, true);
        Ok(output)
    }

    async fn prepare_description(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        parsed: BrokerDescribeArguments,
    ) -> Result<(AiCapabilityDescription, AiLoadedCapabilityBinding), AiError> {
        let reference = parsed
            .candidate_reference
            .filter(|reference| crate::valid_sha256(reference))
            .ok_or_else(malformed_broker_arguments)?;
        let capability_id = AiToolId::parse(parsed.capability_id).map_err(|_| stale_selection())?;
        // A discovered or browsed candidate names an opaque reference that
        // only the run it was issued to resolves, from its own session or
        // the discovery cache, to the exact snapshot it was issued with.
        let fence = candidate_reference_fence(principal_reference, run);
        let (search, shown) = session
            .issued_reference(&capability_id, &reference, &fence)
            .or_else(|| self.cached_discovery(&fence, &capability_id, &reference))
            .ok_or_else(stale_selection)?;
        let candidate = search
            .candidates
            .iter()
            .find(|candidate| candidate.id == capability_id)
            .ok_or_else(stale_selection)?;
        self.describe_candidate(principal_reference, run, session, candidate, &shown)
            .await
    }

    async fn describe_candidate(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        candidate: &crate::AiCapabilitySearchCandidate,
        shown: &str,
    ) -> Result<(AiCapabilityDescription, AiLoadedCapabilityBinding), AiError> {
        let capability_id = &candidate.id;
        // Admission is decided from the held candidate first: a candidate
        // this run's rules or brokered tools do not reach is a stale
        // selection, never a distinguishable catalogue-drift outcome.
        if !session.brokers_candidate(candidate) {
            return Err(stale_selection());
        }
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        // The run holds this exact candidate, so reporting catalogue drift
        // discloses nothing the principal was not already shown.
        let (index, entry) = indexes.entry(capability_id).ok_or_else(stale_capability)?;
        // A static tool is loadable only while this run brokers its exact
        // fingerprint. A cached discovery from a run that did, or any other
        // capability family, is the same stale selection as an unknown ID.
        if !session.brokers_entry(index, entry) {
            return Err(stale_selection());
        }
        if candidate.kind != entry.kind {
            return Err(AiError::Forbidden);
        }
        let loaded = self
            .load_entry(&principal, run, &indexes, index, entry)
            .await?;
        // What this principal is shown now, including every admitted
        // sibling root, must be what discovery showed it, whether or not
        // state hidden from it has drifted since: the candidate is loaded
        // from the current index, and any change it can see is stale.
        if loaded.visible_fingerprint != shown {
            return Err(stale_capability());
        }
        let loaded_reference = loaded.audit_reference();
        let expires_in_seconds = (loaded.expires_at - self.clock.now())
            .whole_seconds()
            .max(0);
        let contract = planning_contract(entry, &loaded, &loaded_reference, expires_in_seconds);
        bound_metadata(
            &contract,
            session.limits().maximum_describe_bytes as usize,
            DESCRIBE_BYTES_EXCEEDED,
        )?;
        let operations = if loaded.capability_kind == AiCapabilityKind::GeneratedEntity {
            loaded
                .operations
                .iter()
                .map(|operation| AiCapabilityDescribedOperation {
                    operation_name: operation.operation_name.clone(),
                    capability_id: operation.capability_id.clone(),
                    capability_kind: AiCapabilityKind::GeneratedQuery,
                    capability_fingerprint: operation.capability_fingerprint.clone(),
                })
                .collect()
        } else {
            vec![AiCapabilityDescribedOperation {
                operation_name: entry.operation_name.clone(),
                capability_id: loaded.capability_id.clone(),
                capability_kind: loaded.capability_kind,
                capability_fingerprint: loaded.capability_fingerprint.clone(),
            }]
        };
        let description = AiCapabilityDescription {
            loaded_reference,
            capability_id: loaded.capability_id.clone(),
            capability_kind: loaded.capability_kind,
            capability_fingerprint: loaded.capability_fingerprint.clone(),
            operations,
            contract,
        };
        Ok((description, loaded))
    }

    /// Dispatches one frozen `graphql.capabilities.describe_type` call up to
    /// the rendering of the page.
    ///
    /// The loaded reference must be one this run holds and has not expired;
    /// the capability and the chosen operation are then checked against the
    /// current index and host policy exactly as at execute. The returned
    /// request names the exact root whose signature the host renders.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, an unheld
    /// or expired reference ([`AI_CAPABILITY_SELECTION_STALE`]), drift
    /// ([`AI_CAPABILITY_STALE`]) or an operation the description did not
    /// return ([`AI_CAPABILITY_OPERATION_INVALID`]), and
    /// [`AiError::Forbidden`] for revocation or substitution.
    pub async fn dispatch_describe_type(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityTypeRequest, AiError> {
        self.dispatch_rendered_describe_type(
            principal_reference,
            run,
            session,
            arguments,
            session.limits().maximum_describe_bytes,
            Ok,
        )
        .await
    }

    pub(crate) async fn dispatch_rendered_describe_type<T>(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: u32,
        render: impl FnOnce(AiCapabilityTypeRequest) -> Result<T, AiError>,
    ) -> Result<T, AiError> {
        let parsed: BrokerDescribeTypeArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.loaded_reference)
            || parsed.type_name.is_empty()
            || parsed.type_name.len() > 512
            || parsed.type_name.chars().any(char::is_control)
            || parsed
                .operation
                .as_ref()
                .is_some_and(|operation| !valid_graphql_name(operation))
            || parsed.offset.is_some_and(|offset| offset > 1_000_000)
            || parsed
                .limit
                .is_some_and(|limit| !(1..=crate::AI_CAPABILITY_TYPE_PAGE_MAXIMUM).contains(&limit))
        {
            return Err(malformed_broker_arguments());
        }
        let snapshot = self.loaded_operation_snapshot(run, session, &parsed.loaded_reference)?;
        let loaded = &snapshot.loaded;
        let (target, current) = self
            .prepare_loaded_operation(
                principal_reference,
                run,
                session,
                &snapshot,
                parsed.operation.as_deref(),
            )
            .await?;
        let indexes = &snapshot.indexes;
        let field_descriptions = indexes
            .entry(&loaded.capability_id)
            .map(|(_, entry)| {
                entry
                    .scalar_fields
                    .iter()
                    .map(|field| (field.name.clone(), field.description.clone()))
                    .chain(entry.relationships.iter().map(|relationship| {
                        (relationship.name.clone(), relationship.description.clone())
                    }))
                    .collect()
            })
            .unwrap_or_default();
        let output = render(AiCapabilityTypeRequest {
            field_descriptions,
            maximum_bytes,
            operation: AiCapabilityDescribedOperation {
                operation_name: target.operation_name,
                capability_id: target.capability_id,
                capability_kind: target.capability_kind,
                capability_fingerprint: target.capability_fingerprint,
            },
            type_name: parsed.type_name,
            offset: parsed.offset.unwrap_or(0),
            limit: parsed
                .limit
                .unwrap_or(crate::AI_CAPABILITY_TYPE_PAGE_DEFAULT),
        })?;
        session.replace_loaded(current);
        session.record_describe_type();
        Ok(output)
    }

    /// Retains the next page of one executed continuable page and returns its
    /// model-facing handle.
    ///
    /// Call this after the page has executed through
    /// [`crate::AiRuntime::execute_query_capability_page`], with the page info
    /// it returned. Returns `None`, and retains nothing, when there is no
    /// further page, the end cursor is absent or oversized, the chain has
    /// reached [`AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES`], the loaded binding
    /// has expired, or the execution is not a generated query root.
    ///
    /// The retained state is bound to this session, to the loaded reference
    /// the execution used (and so to its principal, run, attempt, provider
    /// session and every fingerprint proven at load), and to the exact root
    /// and plan of the first page. It expires with the loaded binding. At
    /// most [`AI_CAPABILITY_MAXIMUM_CONTINUATIONS`] handles are retained.
    pub fn record_continuation(
        &self,
        session: &AiCapabilityBrokerSession,
        execution: &AiCapabilityExecution,
        page_info: &crate::AiGraphqlQueryPageInfo,
    ) -> Option<AiCapabilityContinuation> {
        if execution.capability_kind != AiCapabilityKind::GeneratedQuery {
            return None;
        }
        let cursor = page_info.next_cursor()?;
        if cursor.len() > crate::AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES {
            return None;
        }
        let page = execution.page_number().checked_add(1)?;
        let now = self.clock.now();
        // Every handle issued from one first-page execution, however often
        // it is recorded, shares that execution's chain.
        let chain = execution.chain.clone()?;
        if page > AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES
            || chain.exhausted()
            || now >= execution.loaded_expires_at
        {
            return None;
        }
        let handle = hash_json(&json!({
            "version": 1,
            "nonce": Uuid::new_v4(),
            "loaded": execution.audit_reference,
            "page": page,
        }));
        session.record_continuation(
            handle.clone(),
            BrokerContinuation {
                loaded_reference: execution.audit_reference.clone(),
                capability_id: execution.capability_id.clone(),
                contract_fingerprint: execution.contract_fingerprint.clone(),
                operation_name: execution.operation_name.clone(),
                plan: execution.plan.clone(),
                cursor: cursor.to_owned(),
                page,
                expires_at: execution.loaded_expires_at,
                chain,
            },
        );
        Some(AiCapabilityContinuation {
            handle,
            expires_in_seconds: (execution.loaded_expires_at - now).whole_seconds().max(0),
        })
    }

    /// Dispatches one frozen `graphql.capabilities.execute` call up to, but
    /// not including, the resolver.
    ///
    /// A generated read, a brokered reviewed static tool and, for a session
    /// [`AiCapabilityBrokerSession::with_brokered_mutations`] whose bound
    /// rules admit it, a generated mutation resolve here. A mutation is only
    /// resolved ([`AiCapabilityExecution::is_consequential`]): the classified
    /// coordinator classifies, approves and runs it. For a session
    /// [`AiCapabilityBrokerSession::with_brokered_subscriptions`], a generated
    /// subscription of an index compiled in process from a typed catalogue
    /// resolves here too, with its observation, and only resolves
    /// ([`AiCapabilityExecution::is_subscription_wait`]): the wait service
    /// registers it.
    /// The returned closed plan contains public names and finite typed values
    /// only and is compiled by the authoritative schema-derived compiler.
    ///
    /// With `continuation`, the call names a handle
    /// [`Self::record_continuation`] returned for this loaded reference and
    /// must carry no other plan field. The retained plan of the first page is
    /// returned with the server-held cursor
    /// ([`AiCapabilityExecution::continuation_cursor`]), after the same
    /// loaded-binding, index and host-policy checks as a first page. An
    /// unknown, expired or foreign handle is a stale selection.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, for an
    /// unknown loaded reference or an expired binding
    /// ([`AI_CAPABILITY_SELECTION_STALE`]), and for a loaded capability of
    /// which something this principal is shown has changed
    /// ([`AI_CAPABILITY_STALE`]). Drift only in state the principal cannot see
    /// refreshes the binding under the same reference instead. Returns [`AiError::Forbidden`] for a non-read
    /// capability or any revocation or substitution.
    pub async fn authorize_broker_execution(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityExecution, AiError> {
        let parsed: BrokerExecuteArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.loaded_reference)
            || parsed
                .continuation
                .as_ref()
                .is_some_and(|handle| !crate::valid_sha256(handle))
        {
            return Err(malformed_broker_arguments());
        }
        let snapshot = self.loaded_operation_snapshot(run, session, &parsed.loaded_reference)?;
        let loaded = &snapshot.loaded;
        if let Some(handle) = parsed.continuation.clone() {
            return Box::pin(self.authorize_continuation(
                principal_reference,
                run,
                session,
                &snapshot,
                parsed,
                &handle,
            ))
            .await;
        }
        let static_tool = match loaded.capability_kind {
            AiCapabilityKind::GeneratedQuery | AiCapabilityKind::GeneratedEntity => false,
            AiCapabilityKind::ReviewedStatic
                if session
                    .brokered_static_tools
                    .contains(&loaded.capability_fingerprint) =>
            {
                true
            }
            AiCapabilityKind::GeneratedMutation if session.brokers_mutations() => false,
            AiCapabilityKind::GeneratedSubscription if session.brokers_subscriptions() => false,
            _ => return Err(AiError::Forbidden),
        };
        let target = self
            .authorize_loaded_operation(
                principal_reference,
                run,
                session,
                &snapshot,
                parsed.operation.as_deref(),
            )
            .await?;
        // Call shape is validated only once the session is proven to still
        // reach the capability, so a held reference it no longer reaches
        // answers as an unknown one whatever the call carries.
        // Only a subscription takes an observation, and it always does.
        let subscription = loaded.capability_kind == AiCapabilityKind::GeneratedSubscription;
        if subscription != parsed.observation.is_some()
            || (subscription && parsed.maximum_items.is_some())
            || parsed
                .operation
                .as_ref()
                .is_some_and(|operation| !valid_graphql_name(operation))
        {
            return Err(malformed_broker_arguments());
        }
        if parsed.arguments.len() > AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES
            || parsed.selections.len() > 256
            || parsed
                .selections
                .iter()
                .any(|selection| !valid_broker_selection_path(selection))
            || parsed.relationship_arguments.len() > 64
            || parsed.relationship_maximum_items.len() > 64
            || parsed
                .maximum_items
                .is_some_and(|maximum| !(1..=10_000).contains(&maximum))
        {
            return Err(malformed_broker_arguments());
        }
        let mut plan_arguments = serde_json::Value::Object(serde_json::Map::new());
        let mut seen_arguments = BTreeSet::new();
        for argument in parsed.arguments {
            insert_broker_argument(
                &mut plan_arguments,
                &argument.name,
                argument.value,
                &mut seen_arguments,
            )?;
        }
        let mut selections = parsed.selections;
        selections.sort_unstable();
        if selections.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(malformed_broker_arguments());
        }
        let mut relationship_arguments = serde_json::Map::new();
        for relationship in parsed.relationship_arguments {
            if !valid_broker_selection_path(&relationship.path)
                || relationship.arguments.len() > AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES
                || relationship_arguments.contains_key(&relationship.path)
            {
                return Err(malformed_broker_arguments());
            }
            let mut arguments = serde_json::Value::Object(serde_json::Map::new());
            let mut seen = BTreeSet::new();
            for argument in relationship.arguments {
                insert_broker_argument(&mut arguments, &argument.name, argument.value, &mut seen)?;
            }
            relationship_arguments.insert(relationship.path, arguments);
        }
        let mut relationship_maximum_items = serde_json::Map::new();
        for relationship in parsed.relationship_maximum_items {
            if !valid_broker_selection_path(&relationship.path)
                || !(1..=10_000).contains(&relationship.maximum_items)
                || relationship_maximum_items
                    .insert(relationship.path, json!(relationship.maximum_items))
                    .is_some()
            {
                return Err(malformed_broker_arguments());
            }
        }
        if static_tool {
            // A static tool has a fixed server-authored document: it takes
            // arguments only.
            if !selections.is_empty()
                || !relationship_arguments.is_empty()
                || !relationship_maximum_items.is_empty()
                || parsed.maximum_items.is_some()
            {
                return Err(malformed_broker_arguments());
            }
            session.record_execute();
            return Ok(AiCapabilityExecution {
                capability_id: target.capability_id,
                capability_kind: target.capability_kind,
                capability_fingerprint: target.capability_fingerprint,
                contract_fingerprint: target.contract_fingerprint,
                audit_reference: loaded.audit_reference(),
                plan: plan_arguments,
                operation_name: target.operation_name,
                loaded_expires_at: loaded.expires_at,
                chain: None,
                continued: None,
            });
        }
        let mut plan = serde_json::Map::from_iter([
            ("arguments".to_owned(), plan_arguments),
            ("selections".to_owned(), json!(selections)),
            (
                "relationshipArguments".to_owned(),
                serde_json::Value::Object(relationship_arguments),
            ),
            (
                "relationshipMaximumItems".to_owned(),
                serde_json::Value::Object(relationship_maximum_items),
            ),
        ]);
        if let Some(maximum_items) = parsed.maximum_items {
            plan.insert("maximumItems".to_owned(), json!(maximum_items));
        }
        if let Some(observation) = parsed.observation {
            if observation.timeout_seconds == 0 || observation.maximum_events == 0 {
                return Err(malformed_broker_arguments());
            }
            plan.insert(
                "timeoutSeconds".to_owned(),
                json!(observation.timeout_seconds),
            );
            plan.insert(
                "maximumEvents".to_owned(),
                json!(observation.maximum_events),
            );
            if let Some(condition) = observation.condition {
                plan.insert(
                    "condition".to_owned(),
                    json!({
                        "field": condition.field,
                        "operator": condition.operator,
                        "value": condition.value,
                    }),
                );
            }
        }
        // A subscription resolves to one wait and is never continued.
        let chain = (!subscription).then(ContinuationChain::first_page);
        session.record_execute();
        Ok(AiCapabilityExecution {
            capability_id: target.capability_id,
            capability_kind: target.capability_kind,
            capability_fingerprint: target.capability_fingerprint,
            contract_fingerprint: target.contract_fingerprint,
            audit_reference: loaded.audit_reference(),
            plan: serde_json::Value::Object(plan),
            operation_name: target.operation_name,
            loaded_expires_at: loaded.expires_at,
            chain,
            continued: None,
        })
    }

    /// Resolves one continued page: the retained plan and cursor of a handle
    /// this session holds for this exact loaded reference, after the same
    /// checks as a first page.
    async fn authorize_continuation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        snapshot: &LoadedOperationSnapshot,
        parsed: BrokerExecuteArguments,
        handle: &str,
    ) -> Result<AiCapabilityExecution, AiError> {
        let loaded = &snapshot.loaded;
        // The retained query is the whole plan: nothing else may vary. The
        // shape is enforced only after the session is proven to still reach
        // the capability, so a held reference it no longer reaches answers
        // as an unknown one whatever the call carries.
        let operation_valid = parsed
            .operation
            .as_ref()
            .is_none_or(|operation| valid_graphql_name(operation));
        let shape_valid = parsed.arguments.is_empty()
            && parsed.observation.is_none()
            && parsed.selections.is_empty()
            && parsed.relationship_arguments.is_empty()
            && parsed.relationship_maximum_items.is_empty()
            && parsed.maximum_items.is_none()
            && operation_valid;
        let requested_operation = parsed.operation.as_deref().filter(|_| operation_valid);
        if !matches!(
            loaded.capability_kind,
            AiCapabilityKind::GeneratedQuery | AiCapabilityKind::GeneratedEntity
        ) {
            // A capability that is never continued is first checked against
            // the current index and policy exactly as an ordinary execute,
            // so a reference this session no longer reaches answers as it
            // would there (an unknown reference). Only a capability it does
            // reach learns that it cannot be continued.
            Box::pin(self.authorize_loaded_operation(
                principal_reference,
                run,
                session,
                snapshot,
                requested_operation,
            ))
            .await?;
            return Err(AiError::Forbidden);
        }
        // A handle of another loaded reference or session is the same stale
        // selection as an unknown one.
        let loaded_reference = loaded.audit_reference();
        let continuation = session
            .continuation(handle)
            .filter(|continuation| continuation.loaded_reference == loaded_reference)
            .ok_or_else(stale_selection)?;
        if self.clock.now() >= continuation.expires_at {
            return Err(stale_selection());
        }
        // Reserve the execution first, so concurrent redemptions of one
        // chain cannot overspend it, and return it on any refusal below.
        // Every handle of a chain draws on one budget.
        if !continuation.chain.reserve() {
            return Err(stale_selection());
        }
        let checked = async {
            let operation = (loaded.capability_kind == AiCapabilityKind::GeneratedEntity)
                .then_some(continuation.operation_name.as_str());
            let target = self
                .authorize_loaded_operation(principal_reference, run, session, snapshot, operation)
                .await?;
            // The first page's plan stays valid while the root's
            // model-facing contract is unchanged; the page executes
            // against the exact current capability.
            if target.capability_id != continuation.capability_id
                || target.contract_fingerprint != continuation.contract_fingerprint
                || target.capability_kind != AiCapabilityKind::GeneratedQuery
            {
                return Err(stale_capability());
            }
            // The policy checks awaited: the handle must still be retained
            // and unexpired now.
            if !self.continuation_retained(session, handle, continuation.expires_at) {
                return Err(stale_selection());
            }
            // Reached: now the call itself must be a bare continuation of
            // this handle's operation.
            if !shape_valid {
                return Err(malformed_broker_arguments());
            }
            if requested_operation.is_some_and(|operation| operation != continuation.operation_name)
            {
                return Err(invalid_operation());
            }
            Ok(target)
        }
        .await;
        let target = match checked {
            Ok(target) => target,
            Err(error) => {
                continuation.chain.release();
                return Err(error);
            }
        };
        session.record_execute();
        Ok(AiCapabilityExecution {
            capability_id: target.capability_id,
            capability_kind: target.capability_kind,
            capability_fingerprint: target.capability_fingerprint,
            contract_fingerprint: target.contract_fingerprint,
            audit_reference: loaded_reference,
            plan: continuation.plan,
            operation_name: target.operation_name,
            loaded_expires_at: loaded.expires_at,
            chain: Some(continuation.chain),
            continued: Some(ContinuedPage {
                cursor: continuation.cursor,
                page: continuation.page,
                handle: handle.to_owned(),
                expires_at: continuation.expires_at,
                released: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }),
        })
    }

    fn continuation_retained(
        &self,
        session: &AiCapabilityBrokerSession,
        handle: &str,
        expires_at: OffsetDateTime,
    ) -> bool {
        session.continuation(handle).is_some() && self.clock.now() < expires_at
    }

    /// Final admission of one execution, for the executor to call after
    /// host tool policy and the request context are built, immediately
    /// before the resolver runs.
    ///
    /// A first page is always admitted. A continued page is admitted only
    /// while its handle is still retained by `session` and unexpired; on
    /// refusal its reserved chain execution is returned and
    /// [`AiCapabilityExecution::continuation_refused`] reports it, so the
    /// caller answers with [`AI_CAPABILITY_SELECTION_STALE`].
    pub fn continuation_admission<'a>(
        &'a self,
        session: &'a AiCapabilityBrokerSession,
        execution: &'a AiCapabilityExecution,
    ) -> impl Fn() -> bool + Send + Sync + 'a {
        move || {
            let Some(continued) = &execution.continued else {
                return true;
            };
            if self.continuation_retained(session, &continued.handle, continued.expires_at) {
                return true;
            }
            if !continued
                .released
                .swap(true, std::sync::atomic::Ordering::AcqRel)
                && let Some(chain) = &execution.chain
            {
                chain.release();
            }
            false
        }
    }
}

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

impl AiCapabilityRunBinding {
    /// Builds one exact broker run fence from a renewed run lease.
    ///
    /// The provider capability-session binding supplies the fingerprint, so a
    /// delivery-mode, index, bootstrap-tool, projection, model, or reasoning
    /// change invalidates every loaded binding taken under the previous
    /// binding rather than silently reusing it.
    pub fn from_lease(
        lease: &crate::AiRunLease,
        provider_kind: ProviderKind,
        session_binding: &AiProviderCapabilitySessionBinding,
    ) -> Self {
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind,
            provider_session_fingerprint: session_binding.fingerprint().to_owned(),
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_browse;
#[cfg(test)]
mod tests_continuation;
#[cfg(test)]
mod tests_delivery_surface;
#[cfg(test)]
mod tests_describe;
#[cfg(test)]
mod tests_discovery;
#[cfg(test)]
mod tests_discovery_cache;
#[cfg(test)]
mod tests_entity_roots;
#[cfg(test)]
mod tests_mutations;
#[cfg(test)]
mod tests_static_tools;
#[cfg(test)]
mod tests_subscriptions;
#[cfg(test)]
mod tests_visible_state;
