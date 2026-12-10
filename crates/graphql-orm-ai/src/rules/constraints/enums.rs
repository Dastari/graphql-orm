use async_graphql::Enum;
use serde::{Deserialize, Serialize};

use crate::AiApprovalRule;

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
