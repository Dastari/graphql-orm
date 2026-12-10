//! OpenAI background output item, content item, citation, and visible-byte
//! normalization.

use serde_json::Value;

use super::super::normalizer::{normalize_openai_citation, valid_responses_reference};
use crate::{
    ProviderBackgroundRetrievalBinding, ProviderBackgroundStatus, ProviderError, ProviderEvent,
};

pub(super) fn normalize_background_output(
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
