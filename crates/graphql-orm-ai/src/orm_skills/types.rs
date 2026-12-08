use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) const SKILL_POLICY_FORMAT_VERSION: u32 = 1;
pub(super) const MAXIMUM_SKILLS_PER_SCOPE: usize = 100;
pub(super) const MAXIMUM_VERSIONS_BEFORE_PUBLICATION: i64 = 1_000;
pub(super) const LEGACY_SCHEMA_SCAN_PAGE_ROWS: i64 = 16;
pub(super) const LEGACY_SCHEMA_SCAN_PAGE_BYTES: usize = 128 * 1024 * 1024;
pub(super) const MAXIMUM_INSTRUCTION_BYTES: usize = 1024 * 1024;
pub(super) const MAXIMUM_SCHEMA_BYTES: usize = 1024 * 1024;
pub(super) const MAXIMUM_TOOL_FINGERPRINTS: usize = 256;
pub(super) const MAXIMUM_LOGICAL_TYPES: usize = 128;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredAllowedTools {
    pub(super) version: u32,
    pub(super) fingerprints: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredDataPolicy {
    pub(super) version: u32,
    pub(super) maximum_classification: String,
    pub(super) maximum_tool_maturity: String,
    pub(super) required_provider_capabilities: StoredProviderCapabilities,
    pub(super) allowed_proposal_types: Vec<String>,
    pub(super) allowed_ui_intents: Vec<StoredUiIntentBinding>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredUiIntentBinding {
    pub(super) intent_type: String,
    pub(super) descriptor_fingerprint: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredProviderCapabilities {
    pub(super) image_input: bool,
    pub(super) file_input: bool,
    pub(super) structured_output: bool,
    pub(super) custom_tools: bool,
    pub(super) web_search: bool,
    pub(super) image_generation: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredActivationRule {
    pub(super) version: u32,
    pub(super) kind: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredSchemas {
    pub(super) version: u32,
    pub(super) input: serde_json::Value,
    pub(super) output: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredBudgets {
    pub(super) version: u32,
    pub(super) maximum_steps: i64,
    pub(super) maximum_duration_seconds: i64,
    pub(super) maximum_output_tokens: i64,
    pub(super) maximum_cost_microunits: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredProvenance {
    pub(super) version: u32,
    pub(super) source: String,
    pub(super) author_subject: String,
}

pub(super) struct PreparedSkillVersion {
    pub(super) id: Uuid,
    pub(super) version: String,
    pub(super) protected_instructions: serde_json::Value,
    pub(super) allowed_tools: StoredAllowedTools,
    pub(super) data_policy: StoredDataPolicy,
    pub(super) activation_rule: StoredActivationRule,
    pub(super) schemas: StoredSchemas,
    pub(super) budgets: StoredBudgets,
    pub(super) provenance: StoredProvenance,
    pub(super) checksum: String,
    pub(super) enable: bool,
}

pub(super) struct SkillChecksumContent<'a> {
    pub(super) version: &'a str,
    pub(super) instructions: &'a str,
    pub(super) allowed_tools: &'a StoredAllowedTools,
    pub(super) data_policy: &'a StoredDataPolicy,
    pub(super) activation_rule: &'a StoredActivationRule,
    pub(super) schemas: &'a StoredSchemas,
    pub(super) budgets: &'a StoredBudgets,
    pub(super) provenance: &'a StoredProvenance,
}

pub(super) struct ParsedVersion {
    pub(super) allowed_tools: StoredAllowedTools,
    pub(super) data_policy: StoredDataPolicy,
    pub(super) activation_rule: StoredActivationRule,
    pub(super) schemas: StoredSchemas,
    pub(super) budgets: StoredBudgets,
    pub(super) provenance: StoredProvenance,
}

/// Identifies a published skill version whose schema pair exceeds the publication bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiLegacySkillSchema {
    /// Immutable version row ID.
    pub id: Uuid,
    /// Hex SHA-256 of the canonical stored schema envelope (format version, input and output).
    pub schema_digest: String,
}
