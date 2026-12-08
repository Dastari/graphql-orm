use super::support::from_value;
use super::types::{ParsedVersion, SKILL_POLICY_FORMAT_VERSION};
use super::validation::{
    normalized_fingerprints, normalized_logical_types, normalized_stored_ui_intent_bindings,
    validate_budget, validate_schema, validate_version_label,
};
use crate::persistence::{AiSkillRecord, AiSkillVersionRecord};
use crate::{AiError, AiSkillUiIntentBindingView, AiSkillVersionView, AiSkillView};

pub(super) fn skill_view(
    skill: &AiSkillRecord,
    version: Option<&AiSkillVersionRecord>,
) -> Result<AiSkillView, AiError> {
    let current_version = version.map(version_view).transpose()?;
    if skill.enabled && current_version.is_none() {
        return Err(AiError::InvalidConfiguration(
            "enabled skill has no current version".to_owned(),
        ));
    }
    Ok(AiSkillView {
        id: skill.id,
        scope_kind: skill.scope_kind.clone(),
        scope_id: skill.scope_id.clone(),
        tenant_id: skill.tenant_id.clone(),
        name: skill.name.clone(),
        description: skill.description.clone(),
        enabled: skill.enabled,
        current_version,
        row_version: skill.row_version,
        updated_at: skill.updated_at,
    })
}

fn version_view(version: &AiSkillVersionRecord) -> Result<AiSkillVersionView, AiError> {
    let parsed = parse_version(version)?;
    Ok(AiSkillVersionView {
        id: version.id,
        version: version.version.clone(),
        checksum: version.checksum.clone(),
        allowed_tool_fingerprints: parsed.allowed_tools.fingerprints,
        maximum_classification: parsed.data_policy.maximum_classification,
        maximum_tool_maturity: parsed.data_policy.maximum_tool_maturity,
        activation: parsed.activation_rule.kind,
        allowed_proposal_types: parsed.data_policy.allowed_proposal_types,
        allowed_ui_intents: parsed
            .data_policy
            .allowed_ui_intents
            .into_iter()
            .map(|binding| AiSkillUiIntentBindingView {
                intent_type: binding.intent_type,
                descriptor_fingerprint: binding.descriptor_fingerprint,
            })
            .collect(),
        maximum_steps: parsed.budgets.maximum_steps,
        maximum_duration_seconds: parsed.budgets.maximum_duration_seconds,
        maximum_output_tokens: parsed.budgets.maximum_output_tokens,
        maximum_cost_microunits: parsed.budgets.maximum_cost_microunits,
        author_subject: version.author_subject.clone(),
        created_at: version.created_at,
    })
}

pub(super) fn parse_version(version: &AiSkillVersionRecord) -> Result<ParsedVersion, AiError> {
    if !version.published
        || version.checksum.len() != 64
        || !version
            .checksum
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || version.author_subject.trim().is_empty()
        || validate_version_label(&version.version).is_err()
    {
        return Err(AiError::InvalidConfiguration(
            "invalid published skill version".to_owned(),
        ));
    }
    let parsed = ParsedVersion {
        allowed_tools: from_value(version.allowed_tools.clone(), "allowed tools")?,
        data_policy: from_value(version.data_policy.clone(), "data policy")?,
        activation_rule: from_value(version.activation_rule.clone(), "activation rule")?,
        schemas: from_value(version.schemas.clone(), "schemas")?,
        budgets: from_value(version.budgets.clone(), "budgets")?,
        provenance: from_value(version.provenance.clone(), "provenance")?,
    };
    if [
        parsed.allowed_tools.version,
        parsed.data_policy.version,
        parsed.activation_rule.version,
        parsed.schemas.version,
        parsed.budgets.version,
        parsed.provenance.version,
    ]
    .into_iter()
    .any(|value| value != SKILL_POLICY_FORMAT_VERSION)
        || !matches!(
            parsed.data_policy.maximum_classification.as_str(),
            "public" | "internal" | "confidential" | "restricted"
        )
        || !matches!(
            parsed.data_policy.maximum_tool_maturity.as_str(),
            "read_only" | "proposal_only" | "supervised_write"
        )
        || !matches!(
            parsed.activation_rule.kind.as_str(),
            "manual" | "always_for_scope"
        )
        || parsed.provenance.source != "authenticated_graphql"
    {
        return Err(AiError::InvalidConfiguration(
            "unsupported skill policy format".to_owned(),
        ));
    }
    validate_schema(&parsed.schemas.input, "stored skill input")
        .map_err(|_| AiError::InvalidConfiguration("invalid stored skill schema".to_owned()))?;
    validate_schema(&parsed.schemas.output, "stored skill output")
        .map_err(|_| AiError::InvalidConfiguration("invalid stored skill schema".to_owned()))?;
    validate_budget(
        parsed.budgets.maximum_steps,
        parsed.budgets.maximum_duration_seconds,
        parsed.budgets.maximum_output_tokens,
        parsed.budgets.maximum_cost_microunits,
    )
    .map_err(|_| AiError::InvalidConfiguration("invalid stored skill budget".to_owned()))?;
    let canonical_fingerprints = normalized_fingerprints(parsed.allowed_tools.fingerprints.clone())
        .map_err(|_| {
            AiError::InvalidConfiguration("invalid stored skill tool policy".to_owned())
        })?;
    let canonical_proposal_types = normalized_logical_types(
        parsed.data_policy.allowed_proposal_types.clone(),
        "proposal type",
    )
    .map_err(|_| AiError::InvalidConfiguration("invalid stored skill policy".to_owned()))?;
    let canonical_ui_intents =
        normalized_stored_ui_intent_bindings(parsed.data_policy.allowed_ui_intents.clone())
            .map_err(|_| AiError::InvalidConfiguration("invalid stored skill policy".to_owned()))?;
    if canonical_fingerprints != parsed.allowed_tools.fingerprints
        || canonical_proposal_types != parsed.data_policy.allowed_proposal_types
        || canonical_ui_intents != parsed.data_policy.allowed_ui_intents
    {
        return Err(AiError::InvalidConfiguration(
            "noncanonical stored skill policy".to_owned(),
        ));
    }
    Ok(parsed)
}
