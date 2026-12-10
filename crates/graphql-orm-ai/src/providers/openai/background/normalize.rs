//! OpenAI background response envelope and usage normalization.

use serde_json::Value;

use super::super::normalizer::optional_nested_u64;
use super::output::normalize_background_output;
use crate::{
    ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding, ProviderBackgroundStatus,
    ProviderBackgroundUsage, ProviderError, ProviderEvent,
};

pub(in crate::providers::openai) fn normalize_background_response(
    response: &Value,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<ProviderBackgroundObservation, ProviderError> {
    let status = match response.get("status").and_then(Value::as_str) {
        Some("queued") => ProviderBackgroundStatus::Queued,
        Some("in_progress") => ProviderBackgroundStatus::InProgress,
        Some("completed") => ProviderBackgroundStatus::Completed,
        Some("failed") => ProviderBackgroundStatus::Failed,
        Some("incomplete") => ProviderBackgroundStatus::Incomplete,
        Some("cancelled") => ProviderBackgroundStatus::Cancelled,
        _ => return Err(ProviderError::Rejected),
    };
    let metadata = response
        .get("metadata")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if response.get("object").and_then(Value::as_str) != Some("response")
        || response.get("id").and_then(Value::as_str) != Some(binding.response_id())
        || response.get("created_at").and_then(Value::as_i64) != Some(binding.provider_created_at())
        || response.get("background").and_then(Value::as_bool) != Some(true)
        || !response
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| {
                crate::providers::http::echoed_model_matches(binding.provider_model(), model)
            })
        || response.get("max_output_tokens").and_then(Value::as_u64)
            != Some(binding.maximum_output_tokens())
        || response.get("store").and_then(Value::as_bool) != Some(binding.provider_store())
        || metadata
            .get("graphql_orm_ai_submission")
            .and_then(Value::as_str)
            != Some(binding.submission_id().to_string().as_str())
        || metadata
            .get("graphql_orm_ai_binding")
            .and_then(Value::as_str)
            != Some(binding.submission_key())
    {
        return Err(ProviderError::Rejected);
    }

    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or(ProviderError::Rejected)?;
    if output.len() > binding.maximum_output_items()
        || (!status.is_terminal() && !output.is_empty())
    {
        return Err(ProviderError::Rejected);
    }
    let normalized_output = if status.is_terminal() {
        normalize_background_output(output, status, binding)?
    } else {
        Vec::new()
    };
    let usage = if status.is_terminal() {
        Some(normalize_background_usage(response, binding)?)
    } else {
        if response.get("usage").is_some_and(|usage| !usage.is_null()) {
            return Err(ProviderError::Rejected);
        }
        None
    };
    let events = if status == ProviderBackgroundStatus::Completed {
        let usage = usage.ok_or(ProviderError::Rejected)?;
        let mut events = Vec::with_capacity(normalized_output.len().saturating_add(3));
        events.push(ProviderEvent::ResponseStarted {
            response_id: Some(binding.response_id().to_owned()),
        });
        events.extend(normalized_output);
        events.push(ProviderEvent::Usage {
            input_tokens: usage.input_tokens(),
            output_tokens: usage.output_tokens(),
            cached_input_tokens: usage.cached_input_tokens(),
        });
        events.push(ProviderEvent::ResponseCompleted {
            response_id: Some(binding.response_id().to_owned()),
        });
        events
    } else {
        Vec::new()
    };
    ProviderBackgroundObservation::new(status, events, usage)
}

fn normalize_background_usage(
    response: &Value,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<ProviderBackgroundUsage, ProviderError> {
    let usage = response
        .get("usage")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let cached_input_tokens = optional_nested_u64(
        response.get("usage").ok_or(ProviderError::Rejected)?,
        &["input_tokens_details", "cached_tokens"],
    )?;
    let reasoning_tokens = optional_nested_u64(
        response.get("usage").ok_or(ProviderError::Rejected)?,
        &["output_tokens_details", "reasoning_tokens"],
    )?;
    if cached_input_tokens > input_tokens
        || output_tokens > binding.maximum_output_tokens()
        || reasoning_tokens > output_tokens
        || input_tokens.checked_add(output_tokens) != Some(total_tokens)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(ProviderBackgroundUsage::new(
        input_tokens,
        output_tokens,
        cached_input_tokens,
    ))
}
