//! Background-response retrieval bounds and output normalization.

use futures::StreamExt;
use serde_json::Value;

use super::normalizer::{
    normalize_openai_citation, optional_nested_u64, valid_responses_reference,
};
use crate::{
    ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding, ProviderBackgroundStatus,
    ProviderBackgroundUsage, ProviderError, ProviderEvent,
};

#[cfg(feature = "provider-openai-core")]
pub(super) fn openai_background_retrieval_http_error(
    status: reqwest::StatusCode,
) -> Option<ProviderError> {
    if status.is_success() {
        None
    } else if status == reqwest::StatusCode::UNAUTHORIZED {
        Some(ProviderError::CredentialUnavailable)
    } else if status == reqwest::StatusCode::NOT_FOUND
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        Some(if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            ProviderError::RateLimited
        } else {
            ProviderError::Unavailable
        })
    } else {
        Some(ProviderError::Rejected)
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn bounded_provider_json(
    response: reqwest::Response,
    maximum_bytes: usize,
) -> Result<Value, ProviderError> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
        if body.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(ProviderError::Rejected);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ProviderError::Rejected)
}

#[cfg(feature = "provider-openai-core")]
pub(super) fn normalize_background_response(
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
                super::super::http::echoed_model_matches(binding.provider_model(), model)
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

#[cfg(feature = "provider-openai-core")]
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

#[cfg(feature = "provider-openai-core")]
fn normalize_background_output(
    output: &[Value],
    status: ProviderBackgroundStatus,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut events = Vec::new();
    let mut visible_bytes = 0_usize;
    let mut content_items = 0_usize;
    for (output_index, item) in output.iter().enumerate() {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if item.get("role").and_then(Value::as_str) != Some("assistant")
                    || item
                        .get("id")
                        .and_then(Value::as_str)
                        .is_none_or(|id| !valid_responses_reference(id))
                {
                    return Err(ProviderError::Rejected);
                }
                let message_status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                if (status == ProviderBackgroundStatus::Completed && message_status != "completed")
                    || (status != ProviderBackgroundStatus::Completed
                        && !matches!(message_status, "in_progress" | "completed" | "incomplete"))
                {
                    return Err(ProviderError::Rejected);
                }
                let output_item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                let output_index =
                    u32::try_from(output_index).map_err(|_| ProviderError::Rejected)?;
                let content = item
                    .get("content")
                    .and_then(Value::as_array)
                    .ok_or(ProviderError::Rejected)?;
                content_items = content_items
                    .checked_add(content.len())
                    .filter(|count| *count <= binding.maximum_content_items())
                    .ok_or(ProviderError::Rejected)?;
                for (content_index, content_item) in content.iter().enumerate() {
                    normalize_background_content_item(
                        content_item,
                        output_item_id,
                        output_index,
                        u32::try_from(content_index).map_err(|_| ProviderError::Rejected)?,
                        binding,
                        &mut visible_bytes,
                        &mut content_items,
                        &mut events,
                    )?;
                }
            }
            Some("reasoning") => {
                if item
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| !valid_responses_reference(id))
                {
                    return Err(ProviderError::Rejected);
                }
                let summaries = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .ok_or(ProviderError::Rejected)?;
                content_items = content_items
                    .checked_add(summaries.len())
                    .filter(|count| *count <= binding.maximum_content_items())
                    .ok_or(ProviderError::Rejected)?;
                for summary in summaries {
                    if summary.get("type").and_then(Value::as_str) != Some("summary_text") {
                        return Err(ProviderError::Rejected);
                    }
                    let text = summary
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or(ProviderError::Rejected)?;
                    record_background_visible_bytes(
                        &mut visible_bytes,
                        text.len(),
                        binding.maximum_visible_bytes(),
                    )?;
                    events.push(ProviderEvent::ReasoningSummaryDelta {
                        text: text.to_owned(),
                    });
                }
            }
            _ => return Err(ProviderError::Rejected),
        }
    }
    Ok(events)
}

#[cfg(feature = "provider-openai-core")]
#[allow(clippy::too_many_arguments)]
fn normalize_background_content_item(
    item: &Value,
    output_item_id: &str,
    output_index: u32,
    content_index: u32,
    binding: &ProviderBackgroundRetrievalBinding,
    visible_bytes: &mut usize,
    content_items: &mut usize,
    events: &mut Vec<ProviderEvent>,
) -> Result<(), ProviderError> {
    match item.get("type").and_then(Value::as_str) {
        Some("output_text") => {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            record_background_visible_bytes(
                visible_bytes,
                text.len(),
                binding.maximum_visible_bytes(),
            )?;
            events.push(ProviderEvent::TextDelta {
                text: text.to_owned(),
            });
            let annotations = item
                .get("annotations")
                .and_then(Value::as_array)
                .ok_or(ProviderError::Rejected)?;
            *content_items = content_items
                .checked_add(annotations.len())
                .filter(|count| *count <= binding.maximum_content_items())
                .ok_or(ProviderError::Rejected)?;
            for annotation in annotations {
                if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
                    return Err(ProviderError::Rejected);
                }
                let maximum_end =
                    u32::try_from(text.chars().count()).map_err(|_| ProviderError::Rejected)?;
                let citation = normalize_openai_citation(
                    annotation,
                    output_item_id,
                    output_index,
                    content_index,
                    Some(maximum_end),
                )?;
                let citation_bytes = citation
                    .source_url()
                    .len()
                    .checked_add(citation.title().map_or(0, str::len))
                    .ok_or(ProviderError::Rejected)?;
                record_background_visible_bytes(
                    visible_bytes,
                    citation_bytes,
                    binding.maximum_visible_bytes(),
                )?;
                events.push(ProviderEvent::Citation { citation });
            }
            Ok(())
        }
        Some("refusal") => {
            let refusal = item
                .get("refusal")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            record_background_visible_bytes(
                visible_bytes,
                refusal.len(),
                binding.maximum_visible_bytes(),
            )?;
            events.push(ProviderEvent::TextDelta {
                text: refusal.to_owned(),
            });
            Ok(())
        }
        _ => Err(ProviderError::Rejected),
    }
}

#[cfg(feature = "provider-openai-core")]
fn record_background_visible_bytes(
    total: &mut usize,
    additional: usize,
    maximum: usize,
) -> Result<(), ProviderError> {
    *total = total
        .checked_add(additional)
        .filter(|bytes| *bytes <= maximum)
        .ok_or(ProviderError::Rejected)?;
    Ok(())
}
