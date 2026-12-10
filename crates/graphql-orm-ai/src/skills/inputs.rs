use async_graphql::{Enum, InputObject};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::AiScopeInput;

/// Server-recognized skill activation rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiSkillActivationInput {
    /// A trusted planner must select the skill explicitly.
    Manual,
    /// The skill is considered for every run in its exact scope, then still
    /// intersected with current host/tool/egress/budget policy.
    AlwaysForScope,
}

impl AiSkillActivationInput {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AlwaysForScope => "always_for_scope",
        }
    }
}

/// Maximum data classification a skill may request from current policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiSkillClassificationInput {
    /// Public data only.
    Public,
    /// Internal application data or lower.
    Internal,
    /// Confidential data or lower.
    Confidential,
    /// Restricted data or lower. Secret material is never selectable.
    Restricted,
}

impl AiSkillClassificationInput {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::Confidential => "confidential",
            Self::Restricted => "restricted",
        }
    }
}

/// Maximum tool maturity a skill may request from current policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiSkillMaturityInput {
    /// Read-only application operations.
    ReadOnly,
    /// Read-only operations plus AI-owned proposal staging.
    ProposalOnly,
    /// Explicitly registered writes with independent one-shot approval.
    SupervisedWrite,
}

impl AiSkillMaturityInput {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ProposalOnly => "proposal_only",
            Self::SupervisedWrite => "supervised_write",
        }
    }
}

/// Provider capabilities a skill may require; all are requests that routing
/// policy may further narrow or reject.
#[derive(Clone, Debug, Default, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSkillProviderCapabilitiesInput {
    /// Requires model image input.
    pub image_input: bool,
    /// Requires model file input.
    pub file_input: bool,
    /// Requires structured JSON-schema output.
    pub structured_output: bool,
    /// Requires custom application tools.
    pub custom_tools: bool,
    /// Requires separately authorized provider web search.
    pub web_search: bool,
    /// Requires provider image generation.
    pub image_generation: bool,
}

/// Hard per-run ceilings embedded in one immutable skill version.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSkillBudgetInput {
    /// Maximum model/tool steps.
    pub maximum_steps: i64,
    /// Maximum wall-clock duration in seconds.
    pub maximum_duration_seconds: i64,
    /// Maximum total model output tokens.
    pub maximum_output_tokens: i64,
    /// Optional maximum deployment-defined cost in microunits.
    pub maximum_cost_microunits: Option<i64>,
}

/// Exact registered UI-intent contract requested by one skill version.
///
/// This binding grants no navigation or referenced-resource authority.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSkillUiIntentBindingInput {
    /// Stable logical intent type.
    pub intent_type: String,
    /// Exact registered descriptor fingerprint.
    pub descriptor_fingerprint: String,
}

/// Creates or CAS-updates safe logical skill metadata. New skills are always
/// disabled until a version is published.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UpsertAiSkillInput {
    /// Existing skill ID, or absent to create.
    pub id: Option<Uuid>,
    /// Exact owning application scope.
    pub scope: AiScopeInput,
    /// User-visible skill name.
    pub name: String,
    /// Safe user-visible description; not model instructions.
    pub description: String,
    /// Expected CAS version for update; absent only on create.
    pub expected_version: Option<i64>,
}

/// Publishes one immutable protected skill version and makes it current.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct PublishAiSkillVersionInput {
    /// Logical skill receiving the version.
    pub skill_id: Uuid,
    /// Expected current skill CAS version.
    pub expected_skill_version: i64,
    /// Stable application-defined version label.
    pub version: String,
    /// Trusted instruction text protected before ORM persistence.
    pub instructions: String,
    /// Exact registered tool descriptor fingerprints this version may request.
    pub allowed_tool_fingerprints: Vec<String>,
    /// Maximum data-classification request; current egress policy still wins.
    pub maximum_classification: AiSkillClassificationInput,
    /// Maximum tool maturity request; deployment/scope policy still wins.
    pub maximum_tool_maturity: AiSkillMaturityInput,
    /// Server-recognized activation rule.
    pub activation: AiSkillActivationInput,
    /// JSON Schema 2020-12 for optional skill input.
    pub input_schema: async_graphql::Json<serde_json::Value>,
    /// JSON Schema 2020-12 for optional structured skill output.
    pub output_schema: async_graphql::Json<serde_json::Value>,
    /// Provider capability requests.
    pub required_provider_capabilities: AiSkillProviderCapabilitiesInput,
    /// Exact per-run skill ceilings.
    pub budget: AiSkillBudgetInput,
    /// Registered proposal type IDs this version may select.
    pub allowed_proposal_types: Vec<String>,
    /// Exact registered logical UI-intent contracts this version may suggest.
    pub allowed_ui_intents: Vec<AiSkillUiIntentBindingInput>,
    /// Whether to enable selection after the version commits.
    pub enable: bool,
}

/// CAS input for enabling or disabling a skill's current version.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiSkillEnabledInput {
    /// Logical skill ID.
    pub skill_id: Uuid,
    /// Enabled state.
    pub enabled: bool,
    /// Expected current skill CAS version.
    pub expected_version: i64,
}
