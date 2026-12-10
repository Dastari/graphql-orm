use async_graphql::SimpleObject;
use uuid::Uuid;

use super::schema_bounds::schema_exceeds_publication_bounds;

/// Redacted immutable skill-version metadata.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSkillVersionView {
    /// Immutable version row ID.
    pub id: Uuid,
    /// Application-defined version label.
    pub version: String,
    /// Stable content checksum.
    pub checksum: String,
    /// Exact tool descriptor fingerprints.
    pub allowed_tool_fingerprints: Vec<String>,
    /// Stable maximum classification value.
    pub maximum_classification: String,
    /// Stable maximum maturity value.
    pub maximum_tool_maturity: String,
    /// Stable activation value.
    pub activation: String,
    /// Registered proposal type IDs.
    pub allowed_proposal_types: Vec<String>,
    /// Registered logical UI-intent bindings; never frontend routes.
    pub allowed_ui_intents: Vec<AiSkillUiIntentBindingView>,
    /// Maximum model/tool steps.
    pub maximum_steps: i64,
    /// Maximum wall-clock duration in seconds.
    pub maximum_duration_seconds: i64,
    /// Maximum output tokens.
    pub maximum_output_tokens: i64,
    /// Optional maximum cost in microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Author subject.
    pub author_subject: String,
    /// Publication timestamp in Unix seconds.
    pub created_at: i64,
}

/// Redacted exact UI-intent binding on an immutable skill version.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSkillUiIntentBindingView {
    /// Stable logical intent type.
    pub intent_type: String,
    /// Exact registered descriptor fingerprint.
    pub descriptor_fingerprint: String,
}

/// Redacted logical skill with its current published version metadata.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSkillView {
    /// Skill ID.
    pub id: Uuid,
    /// Exact scope kind.
    pub scope_kind: String,
    /// Exact scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// User-visible name.
    pub name: String,
    /// Safe description.
    pub description: String,
    /// Whether selection is enabled.
    pub enabled: bool,
    /// Current immutable version metadata.
    pub current_version: Option<AiSkillVersionView>,
    /// Skill CAS version.
    pub row_version: i64,
    /// Update timestamp in Unix seconds.
    pub updated_at: i64,
}

/// Protected current skill resolved for a freshly authorized run.
///
/// This value proves only that one enabled, published, checksum-valid version
/// was opened under the current scope protection policy. It grants no tool,
/// resolver, mutation, egress, provider, budget, proposal, or UI authority.
/// Every listed request must be intersected with current independent policy.
#[derive(Clone, Debug)]
pub struct AiResolvedSkill {
    /// Logical skill metadata.
    pub skill: AiSkillView,
    /// Trusted protected instruction text.
    pub instructions: String,
    /// Input JSON schema.
    pub input_schema: serde_json::Value,
    /// Output JSON schema.
    pub output_schema: serde_json::Value,
    /// Redacted provider capability request object.
    pub required_provider_capabilities: serde_json::Value,
}

impl AiResolvedSkill {
    /// Whether the stored input or output schema exceeds today's publication bounds.
    ///
    /// A legacy schema may still be used on the stored-version read path.
    /// Publishing it as a new version requires bringing it within the bounds.
    pub fn has_legacy_schema(&self) -> bool {
        schema_exceeds_publication_bounds(&self.input_schema)
            || schema_exceeds_publication_bounds(&self.output_schema)
    }
}
