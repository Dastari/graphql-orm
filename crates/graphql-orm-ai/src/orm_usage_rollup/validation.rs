use crate::persistence::{AiExternalUsageEntryRecord, AiUsageEntryRecord};
use crate::{AiError, AiScope};

pub(super) fn validate_orm_channels(
    record: &AiUsageEntryRecord,
) -> Result<(i64, i64, i64), AiError> {
    if record.input_tokens < 0
        || record.cached_input_tokens < 0
        || record.cache_write_input_tokens < 0
        || record.output_tokens < 0
        || record.reasoning_output_tokens < 0
        || record.tool_units < 0
        || record.image_units < 0
        || record.cost_microunits.is_some_and(|cost| cost < 0)
        || record
            .cache_savings_microunits
            .is_some_and(|savings| savings < 0)
    {
        return Err(AiError::InvalidConfiguration(
            "corrupt negative AI usage ledger record".to_owned(),
        ));
    }
    let input_subchannels = record
        .cached_input_tokens
        .checked_add(record.cache_write_input_tokens)
        .ok_or_else(|| {
            AiError::InvalidConfiguration("corrupt AI usage input sub-channel overflow".to_owned())
        })?;
    let uncached_input = record
        .input_tokens
        .checked_sub(input_subchannels)
        .filter(|value| *value >= 0)
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "corrupt AI usage cached/cache-write tokens exceed total input".to_owned(),
            )
        })?;
    let standard_output = record
        .output_tokens
        .checked_sub(record.reasoning_output_tokens)
        .filter(|value| *value >= 0)
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "corrupt AI usage reasoning tokens exceed total output".to_owned(),
            )
        })?;
    let total_tokens = checked_five_channel_sum(
        uncached_input,
        record.cached_input_tokens,
        record.cache_write_input_tokens,
        standard_output,
        record.reasoning_output_tokens,
    )?;
    Ok((uncached_input, standard_output, total_tokens))
}

pub(super) fn validate_external_channels(
    record: &AiExternalUsageEntryRecord,
) -> Result<i64, AiError> {
    if record.uncached_input_tokens < 0
        || record.cached_input_tokens < 0
        || record.cache_write_input_tokens < 0
        || record.output_tokens < 0
        || record.reasoning_output_tokens < 0
        || record.cost_microunits.is_some_and(|cost| cost < 0)
        || record
            .cache_savings_microunits
            .is_some_and(|savings| savings < 0)
    {
        return Err(AiError::InvalidConfiguration(
            "corrupt negative external AI usage ledger record".to_owned(),
        ));
    }
    checked_five_channel_sum(
        record.uncached_input_tokens,
        record.cached_input_tokens,
        record.cache_write_input_tokens,
        record.output_tokens,
        record.reasoning_output_tokens,
    )
}

pub(super) fn checked_five_channel_sum(
    uncached_input: i64,
    cached_input: i64,
    cache_write_input: i64,
    output: i64,
    reasoning_output: i64,
) -> Result<i64, AiError> {
    uncached_input
        .checked_add(cached_input)
        .and_then(|value| value.checked_add(cache_write_input))
        .and_then(|value| value.checked_add(output))
        .and_then(|value| value.checked_add(reasoning_output))
        .ok_or_else(|| AiError::InvalidConfiguration("AI usage token sum overflow".to_owned()))
}

pub(super) fn to_non_negative_i64(value: u64) -> Result<i64, AiError> {
    i64::try_from(value)
        .map_err(|_| AiError::InvalidInput("external usage counter exceeds storage".to_owned()))
}

pub(super) fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope_no_control_or_format(scope, "invalid AI usage scope")
}
