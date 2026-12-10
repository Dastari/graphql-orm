//! Validation, content protection, and checksum preparation for skill versions.

use agql_auth::AuthPrincipal;
use uuid::Uuid;

use super::super::service::OrmAiSkillCatalogService;
use super::super::support::map_protection;
use super::super::types::{
    PreparedSkillVersion, SKILL_POLICY_FORMAT_VERSION, SkillChecksumContent, StoredActivationRule,
    StoredAllowedTools, StoredBudgets, StoredDataPolicy, StoredProvenance,
    StoredProviderCapabilities, StoredSchemas,
};
use super::super::validation::{
    normalized_fingerprints, normalized_logical_types, normalized_ui_intent_bindings,
    skill_checksum, validate_budget, validate_instruction_text, validate_published_schema,
    validate_version_label,
};
use crate::orm_support::content_context;
use crate::{AiError, AiScope, PublishAiSkillVersionInput};

impl OrmAiSkillCatalogService {
    pub(super) async fn prepare_version(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        input: PublishAiSkillVersionInput,
    ) -> Result<PreparedSkillVersion, AiError> {
        validate_version_label(&input.version)?;
        validate_instruction_text(&input.instructions)?;
        let allowed_tools = normalized_fingerprints(input.allowed_tool_fingerprints)?;
        let allowed_proposal_types =
            normalized_logical_types(input.allowed_proposal_types, "proposal type")?;
        let allowed_ui_intents = normalized_ui_intent_bindings(input.allowed_ui_intents)?;
        validate_published_schema(&input.input_schema.0, "skill input")?;
        validate_published_schema(&input.output_schema.0, "skill output")?;
        validate_budget(
            input.budget.maximum_steps,
            input.budget.maximum_duration_seconds,
            input.budget.maximum_output_tokens,
            input.budget.maximum_cost_microunits,
        )?;

        let id = Uuid::new_v4();
        let policy = self.ready_protection_policy(principal, scope).await?;
        let envelope = self
            .content_protector
            .protect(
                &policy,
                &content_context(
                    "graphql_orm_ai_skill_versions",
                    id,
                    "protected_instructions",
                    scope,
                ),
                serde_json::Value::String(input.instructions.clone()),
            )
            .await
            .map_err(map_protection)?;
        let protected_instructions =
            serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)?;
        let allowed_tools = StoredAllowedTools {
            version: SKILL_POLICY_FORMAT_VERSION,
            fingerprints: allowed_tools,
        };
        let data_policy = StoredDataPolicy {
            version: SKILL_POLICY_FORMAT_VERSION,
            maximum_classification: input.maximum_classification.as_str().to_owned(),
            maximum_tool_maturity: input.maximum_tool_maturity.as_str().to_owned(),
            required_provider_capabilities: StoredProviderCapabilities {
                image_input: input.required_provider_capabilities.image_input,
                file_input: input.required_provider_capabilities.file_input,
                structured_output: input.required_provider_capabilities.structured_output,
                custom_tools: input.required_provider_capabilities.custom_tools,
                web_search: input.required_provider_capabilities.web_search,
                image_generation: input.required_provider_capabilities.image_generation,
            },
            allowed_proposal_types,
            allowed_ui_intents,
        };
        let activation_rule = StoredActivationRule {
            version: SKILL_POLICY_FORMAT_VERSION,
            kind: input.activation.as_str().to_owned(),
        };
        let schemas = StoredSchemas {
            version: SKILL_POLICY_FORMAT_VERSION,
            input: input.input_schema.0,
            output: input.output_schema.0,
        };
        let budgets = StoredBudgets {
            version: SKILL_POLICY_FORMAT_VERSION,
            maximum_steps: input.budget.maximum_steps,
            maximum_duration_seconds: input.budget.maximum_duration_seconds,
            maximum_output_tokens: input.budget.maximum_output_tokens,
            maximum_cost_microunits: input.budget.maximum_cost_microunits,
        };
        let provenance = StoredProvenance {
            version: SKILL_POLICY_FORMAT_VERSION,
            source: "authenticated_graphql".to_owned(),
            author_subject: principal.subject().to_owned(),
        };
        let checksum = skill_checksum(SkillChecksumContent {
            version: &input.version,
            instructions: &input.instructions,
            allowed_tools: &allowed_tools,
            data_policy: &data_policy,
            activation_rule: &activation_rule,
            schemas: &schemas,
            budgets: &budgets,
            provenance: &provenance,
        })?;
        Ok(PreparedSkillVersion {
            id,
            version: input.version,
            protected_instructions,
            allowed_tools,
            data_policy,
            activation_rule,
            schemas,
            budgets,
            provenance,
            checksum,
            enable: input.enable,
        })
    }
}
