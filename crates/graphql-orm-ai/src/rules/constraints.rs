use std::collections::BTreeSet;

use async_graphql::Enum;
use serde::{Deserialize, Serialize};

use crate::{AiApprovalRule, AiError, DataClassification, ProviderKind, ToolMaturity};

/// Minimum approval behavior imposed by a rule hierarchy.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Enum,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiRuleApprovalRequirement {
    /// Preserve the registered descriptor and current host approval policy.
    DescriptorPolicy,
    /// Require a one-shot approval for every otherwise allowed application
    /// tool, including read-only tools.
    OneShotForAllApplicationTools,
    /// No application tool is model-callable under this rule set.
    NeverApplicationTools,
}

impl AiRuleApprovalRequirement {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DescriptorPolicy => "descriptor_policy",
            Self::OneShotForAllApplicationTools => "one_shot_for_all_application_tools",
            Self::NeverApplicationTools => "never_application_tools",
        }
    }

    /// Applies this minimum to an independently registered tool rule.
    pub const fn apply(self, descriptor: AiApprovalRule) -> AiApprovalRule {
        match self {
            Self::DescriptorPolicy => descriptor,
            Self::OneShotForAllApplicationTools => match descriptor {
                AiApprovalRule::Never => AiApprovalRule::Never,
                AiApprovalRule::None | AiApprovalRule::Policy | AiApprovalRule::OneShot => {
                    AiApprovalRule::OneShot
                }
            },
            Self::NeverApplicationTools => AiApprovalRule::Never,
        }
    }
}

/// Optional provider capability constrained by hierarchical rules.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Enum,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiRuleProviderCapability {
    /// Streaming model output.
    Streaming,
    /// Image input.
    ImageInput,
    /// File input.
    FileInput,
    /// Custom application tools.
    CustomTools,
    /// Parallel custom application tools.
    ParallelToolCalls,
    /// JSON-schema structured output.
    StructuredOutput,
    /// Provider-generated visible reasoning summaries, never hidden reasoning.
    VisibleReasoningSummaries,
    /// Provider web search.
    WebSearch,
    /// Provider file search or retained file indexes.
    FileSearch,
    /// Provider code execution.
    CodeExecution,
    /// Provider image generation.
    ImageGeneration,
    /// Embedding generation.
    Embeddings,
    /// Background provider execution or webhooks.
    Background,
    /// Provider-retained response continuation.
    ProviderRetainedContinuation,
    /// Provider-independent stateless conversation replay.
    StatelessContinuation,
}

impl AiRuleProviderCapability {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Streaming => "streaming",
            Self::ImageInput => "image_input",
            Self::FileInput => "file_input",
            Self::CustomTools => "custom_tools",
            Self::ParallelToolCalls => "parallel_tool_calls",
            Self::StructuredOutput => "structured_output",
            Self::VisibleReasoningSummaries => "visible_reasoning_summaries",
            Self::WebSearch => "web_search",
            Self::FileSearch => "file_search",
            Self::CodeExecution => "code_execution",
            Self::ImageGeneration => "image_generation",
            Self::Embeddings => "embeddings",
            Self::Background => "background",
            Self::ProviderRetainedContinuation => "provider_retained_continuation",
            Self::StatelessContinuation => "stateless_continuation",
        }
    }
}

/// Optional run ceilings contributed by one rule layer.
///
/// `None` means that this layer adds no ceiling for that dimension; it never
/// removes a ceiling established by the deployment or a broader layer. A
/// value of zero explicitly permits no capacity in that dimension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRuleBudgetCeilings {
    /// Maximum model/tool steps.
    pub maximum_steps: Option<u64>,
    /// Maximum wall-clock duration in seconds.
    pub maximum_duration_seconds: Option<u64>,
    /// Maximum total output tokens.
    pub maximum_output_tokens: Option<u64>,
    /// Maximum deployment-defined cost in microunits.
    pub maximum_cost_microunits: Option<u64>,
    /// Maximum provider calls.
    pub maximum_provider_calls: Option<u64>,
    /// Maximum provider/application tool units.
    pub maximum_tool_units: Option<u64>,
    /// Maximum completed provider-hosted web searches across one run.
    #[serde(default)]
    pub maximum_web_search_calls: Option<u64>,
    /// Maximum image units.
    pub maximum_image_units: Option<u64>,
}

impl AiRuleBudgetCeilings {
    fn validate(&self) -> Result<(), AiError> {
        if self.maximum_steps.is_some_and(|value| value > 10_000)
            || self
                .maximum_duration_seconds
                .is_some_and(|value| value > 604_800)
            || self
                .maximum_output_tokens
                .is_some_and(|value| value > 100_000_000)
            || self
                .maximum_cost_microunits
                .is_some_and(|value| value > 1_000_000_000_000_000)
            || self
                .maximum_provider_calls
                .is_some_and(|value| value > 10_000)
            || self
                .maximum_tool_units
                .is_some_and(|value| value > 1_000_000)
            || self
                .maximum_web_search_calls
                .is_some_and(|value| value > 10_000)
            || self
                .maximum_image_units
                .is_some_and(|value| value > 1_000_000)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid hierarchical rule budget ceilings".to_owned(),
            ));
        }
        Ok(())
    }

    fn narrow(&self, other: &Self) -> Self {
        Self {
            maximum_steps: minimum_optional(self.maximum_steps, other.maximum_steps),
            maximum_duration_seconds: minimum_optional(
                self.maximum_duration_seconds,
                other.maximum_duration_seconds,
            ),
            maximum_output_tokens: minimum_optional(
                self.maximum_output_tokens,
                other.maximum_output_tokens,
            ),
            maximum_cost_microunits: minimum_optional(
                self.maximum_cost_microunits,
                other.maximum_cost_microunits,
            ),
            maximum_provider_calls: minimum_optional(
                self.maximum_provider_calls,
                other.maximum_provider_calls,
            ),
            maximum_tool_units: minimum_optional(self.maximum_tool_units, other.maximum_tool_units),
            maximum_web_search_calls: minimum_optional(
                self.maximum_web_search_calls,
                other.maximum_web_search_calls,
            ),
            maximum_image_units: minimum_optional(
                self.maximum_image_units,
                other.maximum_image_units,
            ),
        }
    }
}

/// Complete constraints contributed by a deployment or one stored rule layer.
///
/// An absent allowlist means this layer does not constrain that dimension. It
/// does not grant access: ordinary registration, enablement, authorization,
/// egress, approval, and budget checks remain independently mandatory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRuleConstraints {
    /// Whether AI remains enabled under this layer.
    pub enabled: bool,
    /// Maximum model-facing data classification.
    pub maximum_classification: DataClassification,
    /// Maximum application-tool maturity.
    pub maximum_tool_maturity: ToolMaturity,
    /// Minimum independent approval behavior.
    pub approval_requirement: AiRuleApprovalRequirement,
    /// Optional exact tool-descriptor fingerprint allowlist.
    pub allowed_tool_fingerprints: Option<BTreeSet<String>>,
    /// Optional provider-family allowlist.
    pub allowed_provider_kinds: Option<BTreeSet<ProviderKind>>,
    /// Optional provider-capability allowlist.
    pub allowed_provider_capabilities: Option<BTreeSet<AiRuleProviderCapability>>,
    /// Whether provider-retained content/state remains eligible for separate
    /// egress authorization.
    pub allow_provider_retention: bool,
    /// Whether user-owned provider credentials remain eligible under separate
    /// secret/configuration policy.
    pub allow_byok: bool,
    /// Run ceilings.
    pub budget: AiRuleBudgetCeilings,
}

impl AiRuleConstraints {
    /// Validates bounded, non-secret constraints.
    ///
    /// # Errors
    ///
    /// Returns an error for secret classification, malformed tool fingerprints,
    /// oversized provider/capability allowlists,
    /// invalid capability combinations, or invalid budget ceilings.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.maximum_classification == DataClassification::Secret {
            return Err(AiError::InvalidConfiguration(
                "hierarchical rules cannot permit secrets".to_owned(),
            ));
        }
        if self
            .allowed_tool_fingerprints
            .as_ref()
            .is_some_and(|values| {
                values.len() > 256
                    || values.iter().any(|value| {
                        value.len() != 64
                            || !value
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    })
            })
            || self
                .allowed_provider_kinds
                .as_ref()
                .is_some_and(|values| values.len() > 16)
            || self
                .allowed_provider_capabilities
                .as_ref()
                .is_some_and(|values| values.len() > 32)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid hierarchical rule allowlist".to_owned(),
            ));
        }
        if self
            .allowed_provider_capabilities
            .as_ref()
            .is_some_and(|values| {
                values.contains(&AiRuleProviderCapability::ParallelToolCalls)
                    && !values.contains(&AiRuleProviderCapability::CustomTools)
            })
        {
            return Err(AiError::InvalidConfiguration(
                "parallel tools require custom-tool capability".to_owned(),
            ));
        }
        self.budget.validate()
    }

    /// Intersects two independently valid constraint sets.
    ///
    /// # Errors
    ///
    /// Returns an error when either input violates the rule contract.
    pub fn narrow(&self, other: &Self) -> Result<Self, AiError> {
        self.validate()?;
        other.validate()?;
        let narrowed = Self {
            enabled: self.enabled && other.enabled,
            maximum_classification: self
                .maximum_classification
                .min(other.maximum_classification),
            maximum_tool_maturity: self.maximum_tool_maturity.min(other.maximum_tool_maturity),
            approval_requirement: self.approval_requirement.max(other.approval_requirement),
            allowed_tool_fingerprints: intersect_optional_sets(
                &self.allowed_tool_fingerprints,
                &other.allowed_tool_fingerprints,
            ),
            allowed_provider_kinds: intersect_optional_sets(
                &self.allowed_provider_kinds,
                &other.allowed_provider_kinds,
            ),
            allowed_provider_capabilities: intersect_optional_sets(
                &self.allowed_provider_capabilities,
                &other.allowed_provider_capabilities,
            ),
            allow_provider_retention: self.allow_provider_retention
                && other.allow_provider_retention,
            allow_byok: self.allow_byok && other.allow_byok,
            budget: self.budget.narrow(&other.budget),
        };
        narrowed.validate()?;
        Ok(narrowed)
    }

    /// Returns whether this set is no broader than `ceiling` in every
    /// dimension.
    ///
    /// # Errors
    ///
    /// Returns an error when either set is invalid.
    pub fn is_no_broader_than(&self, ceiling: &Self) -> Result<bool, AiError> {
        self.validate()?;
        ceiling.validate()?;
        Ok((!self.enabled || ceiling.enabled)
            && self.maximum_classification <= ceiling.maximum_classification
            && self.maximum_tool_maturity <= ceiling.maximum_tool_maturity
            && self.approval_requirement >= ceiling.approval_requirement
            && optional_set_is_subset(
                &self.allowed_tool_fingerprints,
                &ceiling.allowed_tool_fingerprints,
            )
            && optional_set_is_subset(
                &self.allowed_provider_kinds,
                &ceiling.allowed_provider_kinds,
            )
            && optional_set_is_subset(
                &self.allowed_provider_capabilities,
                &ceiling.allowed_provider_capabilities,
            )
            && (!self.allow_provider_retention || ceiling.allow_provider_retention)
            && (!self.allow_byok || ceiling.allow_byok)
            && budget_is_no_broader(&self.budget, &ceiling.budget))
    }
}

/// Deployment-owned hard bounds for hierarchy resolution and GraphQL writes.
///
/// The deployment ceiling is immutable process configuration and cannot be
/// introduced or widened through GraphQL.
#[derive(Clone, Debug)]
pub struct AiRuleDeploymentLimits {
    maximum_hierarchy_depth: usize,
    ceiling: AiRuleConstraints,
}

impl AiRuleDeploymentLimits {
    /// Creates validated deployment rule limits.
    ///
    /// # Errors
    ///
    /// Returns an error unless depth is in `1..=16` and the ceiling is valid.
    pub fn new(
        maximum_hierarchy_depth: usize,
        ceiling: AiRuleConstraints,
    ) -> Result<Self, AiError> {
        if !(1..=16).contains(&maximum_hierarchy_depth) {
            return Err(AiError::InvalidConfiguration(
                "invalid rule hierarchy depth".to_owned(),
            ));
        }
        ceiling.validate()?;
        Ok(Self {
            maximum_hierarchy_depth,
            ceiling,
        })
    }

    /// Maximum broad-to-specific layers.
    pub const fn maximum_hierarchy_depth(&self) -> usize {
        self.maximum_hierarchy_depth
    }

    /// Immutable deployment constraint ceiling.
    pub fn ceiling(&self) -> &AiRuleConstraints {
        &self.ceiling
    }
}

fn minimum_optional(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn intersect_optional_sets<T: Clone + Ord>(
    left: &Option<BTreeSet<T>>,
    right: &Option<BTreeSet<T>>,
) -> Option<BTreeSet<T>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.intersection(right).cloned().collect()),
        (Some(values), None) | (None, Some(values)) => Some(values.clone()),
        (None, None) => None,
    }
}

fn optional_set_is_subset<T: Ord>(
    value: &Option<BTreeSet<T>>,
    ceiling: &Option<BTreeSet<T>>,
) -> bool {
    match (value, ceiling) {
        (None, _) | (Some(_), None) => true,
        (Some(value), Some(ceiling)) => value.is_subset(ceiling),
    }
}

fn budget_is_no_broader(value: &AiRuleBudgetCeilings, ceiling: &AiRuleBudgetCeilings) -> bool {
    let within = |value: Option<u64>, ceiling: Option<u64>| match (value, ceiling) {
        (None, _) | (Some(_), None) => true,
        (Some(value), Some(ceiling)) => value <= ceiling,
    };
    within(value.maximum_steps, ceiling.maximum_steps)
        && within(
            value.maximum_duration_seconds,
            ceiling.maximum_duration_seconds,
        )
        && within(value.maximum_output_tokens, ceiling.maximum_output_tokens)
        && within(
            value.maximum_cost_microunits,
            ceiling.maximum_cost_microunits,
        )
        && within(value.maximum_provider_calls, ceiling.maximum_provider_calls)
        && within(value.maximum_tool_units, ceiling.maximum_tool_units)
        && within(
            value.maximum_web_search_calls,
            ceiling.maximum_web_search_calls,
        )
        && within(value.maximum_image_units, ceiling.maximum_image_units)
}
