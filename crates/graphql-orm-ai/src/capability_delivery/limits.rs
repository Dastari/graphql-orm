//! Capability delivery modes, deployment limits, broker operation identifiers, and sizing helpers.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AiError, AiToolId, ModelToolDefinition};

/// Frozen broker tool identifier for bounded capability discovery.
pub const AI_CAPABILITY_DISCOVER_TOOL_ID: &str = "graphql.capabilities.discover";
/// Frozen broker tool identifier for loading one exact capability contract.
pub const AI_CAPABILITY_DESCRIBE_TOOL_ID: &str = "graphql.capabilities.describe";
/// Frozen broker tool identifier for executing one loaded exact capability.
pub const AI_CAPABILITY_EXECUTE_TOOL_ID: &str = "graphql.capabilities.execute";
/// Frozen broker tool identifier for expanding one named type of a loaded
/// capability's signature (broker version 2).
pub const AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID: &str = "graphql.capabilities.describe_type";

/// Current broker protocol version.
///
/// Version 2 adds the `describe_type` operation, returns compact typed
/// signatures from `describe` instead of the plan schema, discovers one
/// entity capability per entity, and takes the entity's `operation` at
/// `describe_type` and `execute`. The version is hashed into the fixed broker
/// definitions and every fixed-broker session binding, so a session bound
/// under version 1 rebinds once.
pub const AI_CAPABILITY_BROKER_VERSION: u16 = 2;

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
    /// Maximum canonical bytes in one describe planning contract.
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
    pub(super) mode: AiCapabilityDeliveryMode,
}

impl AiCapabilityDeliveryDecision {
    /// Selected reviewed mode.
    pub const fn mode(self) -> AiCapabilityDeliveryMode {
        self.mode
    }
}

/// One frozen capability-broker meta-operation.
///
/// The four operations are the complete crate-owned broker surface. Resolving
/// an operation from a tool identifier is discovery, not authorization: every
/// dispatch still rehydrates the principal, reapplies current host policy and,
/// for [`Self::Execute`] only, passes through ordinary resolver authorization.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCapabilityBrokerOperation {
    /// Bounded authority-neutral search over the current compact index.
    Discover,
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
            Self::Describe => AI_CAPABILITY_DESCRIBE_TOOL_ID,
            Self::DescribeType => AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
            Self::Execute => AI_CAPABILITY_EXECUTE_TOOL_ID,
        }
    }

    /// Whether this operation can reach an application resolver.
    ///
    /// Only [`Self::Execute`] can. Discovery, describe and describe-type
    /// return bounded authority-neutral metadata and grant no execution
    /// authority.
    pub const fn reaches_resolver(self) -> bool {
        matches!(self, Self::Execute)
    }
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
