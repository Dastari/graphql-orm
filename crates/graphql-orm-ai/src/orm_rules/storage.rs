use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::orm_support::map_orm;
use crate::persistence::AiScopePolicyRecord;
use crate::{
    AiError, AiRuleApprovalRequirement, AiRuleBudgetCeilings, AiRuleConstraints, AiRulePolicyView,
    AiRuleProviderCapability, AiScope, DataClassification, ProviderKind, ToolMaturity,
};

use super::support::{
    classification_value, maturity_value, validate_record_identity, vec_to_unique_set,
};

const RULE_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRulePolicy {
    format_version: u32,
    enabled: bool,
    maximum_classification: DataClassification,
    maximum_tool_maturity: ToolMaturity,
    approval_requirement: AiRuleApprovalRequirement,
    allowed_tool_fingerprints: Option<Vec<String>>,
    allowed_provider_kinds: Option<Vec<ProviderKind>>,
    allowed_provider_capabilities: Option<Vec<AiRuleProviderCapability>>,
    allow_provider_retention: bool,
    allow_byok: bool,
    budget: StoredRuleBudget,
    checksum: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRuleBudget {
    maximum_steps: Option<u64>,
    maximum_duration_seconds: Option<u64>,
    maximum_output_tokens: Option<u64>,
    maximum_cost_microunits: Option<u64>,
    maximum_provider_calls: Option<u64>,
    maximum_tool_units: Option<u64>,
    #[serde(default)]
    maximum_web_search_calls: Option<u64>,
    maximum_image_units: Option<u64>,
}

impl From<&AiRuleBudgetCeilings> for StoredRuleBudget {
    fn from(value: &AiRuleBudgetCeilings) -> Self {
        Self {
            maximum_steps: value.maximum_steps,
            maximum_duration_seconds: value.maximum_duration_seconds,
            maximum_output_tokens: value.maximum_output_tokens,
            maximum_cost_microunits: value.maximum_cost_microunits,
            maximum_provider_calls: value.maximum_provider_calls,
            maximum_tool_units: value.maximum_tool_units,
            maximum_web_search_calls: value.maximum_web_search_calls,
            maximum_image_units: value.maximum_image_units,
        }
    }
}

impl From<StoredRuleBudget> for AiRuleBudgetCeilings {
    fn from(value: StoredRuleBudget) -> Self {
        Self {
            maximum_steps: value.maximum_steps,
            maximum_duration_seconds: value.maximum_duration_seconds,
            maximum_output_tokens: value.maximum_output_tokens,
            maximum_cost_microunits: value.maximum_cost_microunits,
            maximum_provider_calls: value.maximum_provider_calls,
            maximum_tool_units: value.maximum_tool_units,
            maximum_web_search_calls: value.maximum_web_search_calls,
            maximum_image_units: value.maximum_image_units,
        }
    }
}

pub(super) fn stored_policy_value(
    scope: &AiScope,
    constraints: &AiRuleConstraints,
) -> Result<serde_json::Value, AiError> {
    constraints.validate()?;
    let mut stored = StoredRulePolicy {
        format_version: RULE_FORMAT_VERSION,
        enabled: constraints.enabled,
        maximum_classification: constraints.maximum_classification,
        maximum_tool_maturity: constraints.maximum_tool_maturity,
        approval_requirement: constraints.approval_requirement,
        allowed_tool_fingerprints: constraints
            .allowed_tool_fingerprints
            .as_ref()
            .map(|values| values.iter().cloned().collect()),
        allowed_provider_kinds: constraints
            .allowed_provider_kinds
            .as_ref()
            .map(|values| values.iter().cloned().collect()),
        allowed_provider_capabilities: constraints
            .allowed_provider_capabilities
            .as_ref()
            .map(|values| values.iter().copied().collect()),
        allow_provider_retention: constraints.allow_provider_retention,
        allow_byok: constraints.allow_byok,
        budget: (&constraints.budget).into(),
        checksum: String::new(),
    };
    stored.checksum = stored_checksum(scope, &stored)?;
    serde_json::to_value(stored).map_err(|_| AiError::PersistenceFailed)
}

pub(super) fn parse_record(
    record: &AiScopePolicyRecord,
    scope: &AiScope,
) -> Result<AiRuleConstraints, AiError> {
    validate_record_identity(record, scope).map_err(map_orm)?;
    let stored: StoredRulePolicy = serde_json::from_value(record.capabilities.clone())
        .map_err(|_| AiError::InvalidConfiguration("invalid stored rule policy".to_owned()))?;
    if stored.format_version != RULE_FORMAT_VERSION
        || stored.enabled != record.enabled
        || maturity_value(stored.maximum_tool_maturity) != record.maximum_tool_maturity
        || stored.checksum != stored_checksum(scope, &stored)?
    {
        return Err(AiError::InvalidConfiguration(
            "stored rule policy integrity mismatch".to_owned(),
        ));
    }
    let constraints = AiRuleConstraints {
        enabled: stored.enabled,
        maximum_classification: stored.maximum_classification,
        maximum_tool_maturity: stored.maximum_tool_maturity,
        approval_requirement: stored.approval_requirement,
        allowed_tool_fingerprints: vec_to_unique_set(stored.allowed_tool_fingerprints)?,
        allowed_provider_kinds: vec_to_unique_set(stored.allowed_provider_kinds)?,
        allowed_provider_capabilities: vec_to_unique_set(stored.allowed_provider_capabilities)?,
        allow_provider_retention: stored.allow_provider_retention,
        allow_byok: stored.allow_byok,
        budget: stored.budget.into(),
    };
    constraints
        .validate()
        .map_err(|_| AiError::InvalidConfiguration("invalid stored rule constraints".to_owned()))?;
    Ok(constraints)
}

fn stored_checksum(scope: &AiScope, stored: &StoredRulePolicy) -> Result<String, AiError> {
    let value = serde_json::json!({
        "format": "graphql-orm-ai-rule-policy-v1",
        "scope": scope,
        "format_version": stored.format_version,
        "enabled": stored.enabled,
        "maximum_classification": stored.maximum_classification,
        "maximum_tool_maturity": stored.maximum_tool_maturity,
        "approval_requirement": stored.approval_requirement,
        "allowed_tool_fingerprints": stored.allowed_tool_fingerprints,
        "allowed_provider_kinds": stored.allowed_provider_kinds,
        "allowed_provider_capabilities": stored.allowed_provider_capabilities,
        "allow_provider_retention": stored.allow_provider_retention,
        "allow_byok": stored.allow_byok,
        "budget": stored.budget,
    });
    let bytes = serde_json::to_vec(&value).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn rule_view(
    record: &AiScopePolicyRecord,
    scope: &AiScope,
) -> Result<AiRulePolicyView, AiError> {
    let constraints = parse_record(record, scope)?;
    Ok(AiRulePolicyView {
        scope_kind: scope.kind.clone(),
        scope_id: scope.id.clone(),
        tenant_id: scope.tenant_id.clone(),
        enabled: constraints.enabled,
        maximum_classification: classification_value(constraints.maximum_classification).to_owned(),
        maximum_tool_maturity: maturity_value(constraints.maximum_tool_maturity).to_owned(),
        approval_requirement: constraints.approval_requirement.as_str().to_owned(),
        allowed_tool_fingerprints: constraints
            .allowed_tool_fingerprints
            .map(|values| values.into_iter().collect()),
        allowed_provider_kinds: constraints.allowed_provider_kinds.map(|values| {
            values
                .into_iter()
                .map(|value| value.as_str().to_owned())
                .collect()
        }),
        allowed_provider_capabilities: constraints.allowed_provider_capabilities.map(|values| {
            values
                .into_iter()
                .map(|value| value.as_str().to_owned())
                .collect()
        }),
        allow_provider_retention: constraints.allow_provider_retention,
        allow_byok: constraints.allow_byok,
        maximum_steps: constraints.budget.maximum_steps,
        maximum_duration_seconds: constraints.budget.maximum_duration_seconds,
        maximum_output_tokens: constraints.budget.maximum_output_tokens,
        maximum_cost_microunits: constraints.budget.maximum_cost_microunits,
        maximum_provider_calls: constraints.budget.maximum_provider_calls,
        maximum_tool_units: constraints.budget.maximum_tool_units,
        maximum_web_search_calls: constraints.budget.maximum_web_search_calls,
        maximum_image_units: constraints.budget.maximum_image_units,
        row_version: record.row_version,
        updated_at: record.updated_at,
    })
}
