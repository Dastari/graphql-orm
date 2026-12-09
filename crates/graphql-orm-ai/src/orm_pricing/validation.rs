use crate::orm_support::pricing_scope as record_scope;
use crate::persistence::AiPricingPolicyRecord;
use crate::{AiError, AiScope, CreateAiPricingPolicyInput, ProviderKind};

use super::limits::AiPricingCatalogManagementLimits;

const MAXIMUM_MODEL_LENGTH: usize = 200;

pub(super) fn require_route(
    record: &AiPricingPolicyRecord,
    scope: &AiScope,
    provider_kind: &ProviderKind,
    provider_model: &str,
) -> Result<(), AiError> {
    if record_scope(record) != *scope
        || record.provider_kind != provider_kind.as_str()
        || record.provider_model != provider_model
    {
        return Err(AiError::NotFound);
    }
    Ok(())
}

pub(super) fn validate_record(record: &AiPricingPolicyRecord) -> Result<(), AiError> {
    let scope = record_scope(record);
    validate_scope(&scope)?;
    validate_reference(&record.version_reference)?;
    let normalized_model = normalize_model(record.provider_model.clone());
    if record.scope_key != crate::ai_scope_key(&scope)
        || record.id.is_nil()
        || !is_provider_kind(&record.provider_kind)
        || !matches!(normalized_model, Ok(model) if model == record.provider_model)
        || record.fixed_call_microunits < 0
        || record.input_microunits_per_million < 0
        || record.cached_input_microunits_per_million < 0
        || record.output_microunits_per_million < 0
        || record.web_search_microunits_per_call < 0
        || record.file_search_microunits_per_call < 0
        || record.cached_input_microunits_per_million > record.input_microunits_per_million
        || record.created_by_principal_kind.trim().is_empty()
        || record.created_by_subject.trim().is_empty()
    {
        return Err(AiError::InvalidConfiguration(
            "immutable pricing record is corrupt".to_owned(),
        ));
    }
    Ok(())
}

/// Validates one restored immutable pricing row against the current
/// supplied host-attested administration ceiling.
pub(crate) fn validate_restored_pricing_record(
    record: &AiPricingPolicyRecord,
    limits: AiPricingCatalogManagementLimits,
) -> Result<(), AiError> {
    validate_record(record)?;
    let expected_reference = format!("pricing:{}", record.id);
    let rates = [
        (
            record.fixed_call_microunits,
            limits.maximum_fixed_call_microunits(),
        ),
        (
            record.input_microunits_per_million,
            limits.maximum_token_rate_microunits_per_million(),
        ),
        (
            record.cached_input_microunits_per_million,
            limits.maximum_token_rate_microunits_per_million(),
        ),
        (
            record.output_microunits_per_million,
            limits.maximum_token_rate_microunits_per_million(),
        ),
        (
            record.web_search_microunits_per_call,
            limits.maximum_builtin_tool_microunits_per_call(),
        ),
        (
            record.file_search_microunits_per_call,
            limits.maximum_builtin_tool_microunits_per_call(),
        ),
    ];
    if record.version_reference != expected_reference
        || record.created_at <= 0
        || record.scope_kind.chars().any(char::is_control)
        || record.scope_id.chars().any(char::is_control)
        || record
            .tenant_id
            .as_ref()
            .is_some_and(|tenant| tenant.chars().any(char::is_control))
        || !valid_creator_principal_kind(&record.created_by_principal_kind)
        || record.created_by_subject.trim().is_empty()
        || record.created_by_subject.len() > 512
        || record.created_by_subject.chars().any(char::is_control)
        || rates
            .into_iter()
            .any(|(stored, maximum)| u64::try_from(stored).map_or(true, |stored| stored > maximum))
    {
        return Err(AiError::InvalidConfiguration(
            "restored pricing record exceeds deployment policy".to_owned(),
        ));
    }
    Ok(())
}

fn valid_creator_principal_kind(kind: &str) -> bool {
    kind == "user"
        || kind.strip_prefix("api_token:").is_some_and(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'-')
                })
        })
}

pub(super) fn validate_rates(
    input: &CreateAiPricingPolicyInput,
    limits: AiPricingCatalogManagementLimits,
) -> Result<(), AiError> {
    let fixed = u64::try_from(input.fixed_call_microunits);
    let input_rate = u64::try_from(input.input_microunits_per_million);
    let cached_rate = u64::try_from(input.cached_input_microunits_per_million);
    let output_rate = u64::try_from(input.output_microunits_per_million);
    let web_search_rate = u64::try_from(input.web_search_microunits_per_call);
    let file_search_rate = u64::try_from(input.file_search_microunits_per_call);
    if fixed.map_or(true, |value| value > limits.maximum_fixed_call_microunits())
        || input_rate.map_or(true, |value| {
            value > limits.maximum_token_rate_microunits_per_million()
        })
        || cached_rate.map_or(true, |value| {
            value > limits.maximum_token_rate_microunits_per_million()
        })
        || output_rate.map_or(true, |value| {
            value > limits.maximum_token_rate_microunits_per_million()
        })
        || web_search_rate.map_or(true, |value| {
            value > limits.maximum_builtin_tool_microunits_per_call()
        })
        || file_search_rate.map_or(true, |value| {
            value > limits.maximum_builtin_tool_microunits_per_call()
        })
        || input.cached_input_microunits_per_million > input.input_microunits_per_million
    {
        return Err(AiError::InvalidInput(
            "invalid immutable pricing rates".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn normalize_model(model: String) -> Result<String, AiError> {
    let model = model.trim().to_owned();
    if model.is_empty() || model.len() > MAXIMUM_MODEL_LENGTH || model.chars().any(char::is_control)
    {
        return Err(AiError::InvalidInput(
            "invalid pricing provider model".to_owned(),
        ));
    }
    Ok(model)
}

pub(super) fn validate_reference(reference: &str) -> Result<(), AiError> {
    if reference.trim().is_empty()
        || reference.len() > 200
        || reference.chars().any(char::is_control)
    {
        return Err(AiError::InvalidInput(
            "invalid pricing version reference".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope(scope, "invalid AI pricing scope")
}

fn is_provider_kind(kind: &str) -> bool {
    matches!(
        kind,
        "openai"
            | "anthropic"
            | "xai"
            | "ollama"
            | "openai_compatible"
            | "local_harness"
            | "chat_completions"
    )
}
