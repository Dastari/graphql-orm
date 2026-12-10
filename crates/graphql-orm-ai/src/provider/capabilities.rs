use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::AiCapabilityDeliveryMode;

use super::ProviderError;

/// Supported provider family.
///
/// Non-exhaustive: new provider families may be added in minor releases.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderKind {
    /// OpenAI native API.
    OpenAi,
    /// Anthropic native API.
    Anthropic,
    /// xAI/Grok native API.
    Xai,
    /// Ollama local/native API.
    Ollama,
    /// Explicitly configured OpenAI-compatible endpoint.
    OpenAiCompatible,
    /// Deployment-registered installed local harness.
    LocalHarness,
    /// Explicitly configured OpenAI Chat Completions-compatible endpoint.
    ChatCompletions,
}

impl ProviderKind {
    /// Stable configuration/manifest value.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Xai => "xai",
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "openai_compatible",
            Self::LocalHarness => "local_harness",
            Self::ChatCompletions => "chat_completions",
        }
    }
}

/// Capability declaration used for safe route selection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    /// Reviewed capability-definition delivery modes. An empty set admits no
    /// application capability surface even when low-level custom functions
    /// are supported.
    #[serde(default)]
    pub capability_delivery_modes: BTreeSet<AiCapabilityDeliveryMode>,
    /// Streaming text output.
    pub streaming: bool,
    /// Image input.
    pub image_input: bool,
    /// File input.
    pub file_input: bool,
    /// Custom application tools.
    pub custom_tools: bool,
    /// Parallel custom tool calls.
    pub parallel_tool_calls: bool,
    /// JSON-schema structured output.
    pub structured_output: bool,
    /// Provider-generated visible reasoning summaries, never hidden reasoning.
    pub visible_reasoning_summaries: bool,
    /// Provider web search.
    pub web_search: bool,
    /// Provider file search/retention.
    pub file_search: bool,
    /// Provider code execution.
    pub code_execution: bool,
    /// Image generation.
    pub image_generation: bool,
    /// Embeddings.
    pub embeddings: bool,
    /// Background processing/webhooks.
    pub background: bool,
    /// Provider-retained response continuation.
    pub provider_retained_continuation: bool,
    /// Full provider-independent stateless conversation replay.
    pub stateless_continuation: bool,
    /// Executes locally within the configured deployment boundary.
    pub local: bool,
    /// Maximum context tokens when known.
    pub maximum_context_tokens: Option<u64>,
    /// Maximum output tokens when known.
    pub maximum_output_tokens: Option<u64>,
    /// Exact model-specific reasoning-effort profiles reviewed for this
    /// provider registration.
    ///
    /// An empty collection preserves provider defaults but admits no explicit
    /// effort. Profiles are negotiation metadata only and grant no execution,
    /// egress, tool, or reasoning-disclosure authority.
    #[serde(default)]
    pub reasoning_effort_profiles: Vec<ModelReasoningEffortProfile>,
}

impl ProviderCapabilities {
    /// Whether this exact registration declares a reviewed capability
    /// delivery mode. The declaration is negotiation metadata, not authority.
    pub fn supports_capability_delivery(&self, mode: AiCapabilityDeliveryMode) -> bool {
        self.capability_delivery_modes.contains(&mode)
    }

    /// Returns the exact reviewed reasoning-effort profile for `model`.
    ///
    /// `None` means the registration admits only
    /// [`ModelReasoningEffort::Unspecified`] for that model. Duplicate profile
    /// declarations are invalid registration configuration and are therefore
    /// also reported as `None`; capability validation rejects them before
    /// runtime construction.
    pub fn reasoning_effort_profile(&self, model: &str) -> Option<&ModelReasoningEffortProfile> {
        let mut matching = self
            .reasoning_effort_profiles
            .iter()
            .filter(|profile| profile.model() == model);
        let profile = matching.next()?;
        matching.next().is_none().then_some(profile)
    }

    /// Validates one request-selected effort against the exact model profile.
    ///
    /// `Unspecified` always preserves the provider/registration default.
    /// Every explicit effort requires one unique exact-model profile that
    /// admits it.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Unsupported`] for an unregistered or
    /// unsupported explicit value and [`ProviderError::InvalidConfiguration`]
    /// for malformed or duplicate capability profiles.
    pub fn validate_reasoning_effort(
        &self,
        model: &str,
        effort: ModelReasoningEffort,
    ) -> Result<(), ProviderError> {
        self.validate()?;
        if effort == ModelReasoningEffort::Unspecified {
            return Ok(());
        }
        if self
            .reasoning_effort_profile(model)
            .is_some_and(|profile| profile.supports(effort))
        {
            Ok(())
        } else {
            Err(ProviderError::Unsupported)
        }
    }

    pub(crate) fn validate(&self) -> Result<(), ProviderError> {
        let mut models = BTreeSet::new();
        if (!self.custom_tools && !self.capability_delivery_modes.is_empty())
            || self.reasoning_effort_profiles.len() > 256
            || self
                .reasoning_effort_profiles
                .iter()
                .any(|profile| profile.validate().is_err() || !models.insert(profile.model()))
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid provider reasoning-effort profiles".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Closed provider-neutral reasoning-effort selection.
///
/// This controls provider reasoning work only. It never requests, exposes, or
/// authorizes hidden chain-of-thought, and it does not enable visible
/// reasoning summaries or any tool/capability.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    async_graphql::Enum,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum ModelReasoningEffort {
    /// Use the provider or reviewed registration default and omit a wire
    /// override.
    #[default]
    Unspecified,
    /// Explicitly request no reasoning effort. This is distinct from
    /// [`Self::Unspecified`].
    None,
    /// Low reasoning effort.
    Low,
    /// Medium reasoning effort.
    Medium,
    /// High reasoning effort.
    High,
    /// Extra-high reasoning effort.
    #[serde(rename = "xhigh")]
    XHigh,
    /// Maximum reasoning effort.
    Max,
    /// Ultra reasoning effort, only for profiles explicitly admitting it.
    Ultra,
}

impl ModelReasoningEffort {
    /// Stable serialized value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }

    /// Exact provider wire value, or `None` when the provider default must be
    /// preserved by omitting the field.
    pub const fn wire_value(self) -> Option<&'static str> {
        match self {
            Self::Unspecified => None,
            explicit => Some(explicit.as_str()),
        }
    }
}

/// Reviewed supported reasoning-effort set and default for one exact model.
///
/// The profile is provider-registration metadata, not a universal model
/// catalogue. Hosts must build it from their reviewed provider/model contract
/// and replace the registration when that contract changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelReasoningEffortProfile {
    model: String,
    supported: BTreeSet<ModelReasoningEffort>,
    default: ModelReasoningEffort,
}

impl ModelReasoningEffortProfile {
    /// Creates one exact model profile.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the model is a
    /// bounded provider identifier, the supported set is non-empty and
    /// excludes [`ModelReasoningEffort::Unspecified`], and `default` is one of
    /// the supported explicit values.
    pub fn new(
        model: impl Into<String>,
        supported: impl IntoIterator<Item = ModelReasoningEffort>,
        default: ModelReasoningEffort,
    ) -> Result<Self, ProviderError> {
        let profile = Self {
            model: model.into(),
            supported: supported.into_iter().collect(),
            default,
        };
        profile.validate()?;
        Ok(profile)
    }

    fn validate(&self) -> Result<(), ProviderError> {
        if self.model.trim().is_empty()
            || self.model.len() > 200
            || self.model.chars().any(char::is_control)
            || self.supported.is_empty()
            || self.supported.len() > 7
            || self.supported.contains(&ModelReasoningEffort::Unspecified)
            || self.default == ModelReasoningEffort::Unspecified
            || !self.supported.contains(&self.default)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid model reasoning-effort profile".to_owned(),
            ));
        }
        Ok(())
    }

    /// Exact provider model identifier.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Reviewed supported explicit efforts in stable order.
    pub fn supported(&self) -> &BTreeSet<ModelReasoningEffort> {
        &self.supported
    }

    /// Reviewed default used when a request selects
    /// [`ModelReasoningEffort::Unspecified`].
    pub const fn default(&self) -> ModelReasoningEffort {
        self.default
    }

    /// Whether this exact profile admits an explicit effort.
    pub fn supports(&self, effort: ModelReasoningEffort) -> bool {
        effort != ModelReasoningEffort::Unspecified && self.supported.contains(&effort)
    }
}

/// Host-selected visible reasoning-summary request.
///
/// This contract requests only a provider-authored summary intended for end
/// users. It never requests, represents, or authorizes hidden chain-of-thought.
/// Providers that cannot make this distinction must reject [`Self::Auto`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ModelReasoningSummaryRequest {
    /// Do not request or accept a visible reasoning summary.
    #[default]
    Disabled,
    /// Ask the provider to generate its supported automatic visible summary.
    Auto {
        /// Maximum UTF-8 bytes accepted across all summary deltas in this turn.
        maximum_bytes: u64,
    },
}

impl ModelReasoningSummaryRequest {
    /// Creates one bounded automatic visible-summary request.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] unless `maximum_bytes` is in
    /// `1..=1 MiB`.
    pub fn auto(maximum_bytes: u64) -> Result<Self, ProviderError> {
        let request = Self::Auto { maximum_bytes };
        request.validate()?;
        Ok(request)
    }

    /// Returns the accepted summary byte ceiling, or `None` when disabled.
    pub const fn maximum_bytes(self) -> Option<u64> {
        match self {
            Self::Disabled => None,
            Self::Auto { maximum_bytes } => Some(maximum_bytes),
        }
    }

    pub(super) fn validate(self) -> Result<(), ProviderError> {
        if self
            .maximum_bytes()
            .is_some_and(|maximum| !(1..=1024 * 1024).contains(&maximum))
        {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(())
    }
}
