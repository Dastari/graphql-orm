//! Provider event normalization into bounded text and structured output blocks.

use serde_json::json;

use crate::{AiError, ProviderEvent};

use super::types::AiProviderOutputLimits;

pub(super) struct RawBlock {
    pub(super) kind: String,
    pub(super) value: serde_json::Value,
    pub(super) preview_text: String,
    pub(super) byte_count: usize,
    pub(super) line_count: usize,
}

pub(super) fn normalize_blocks(
    events: &[ProviderEvent],
    limits: AiProviderOutputLimits,
) -> Result<Vec<RawBlock>, AiError> {
    let mut blocks = Vec::new();
    let mut pending_kind: Option<&'static str> = None;
    let mut pending_text = String::new();
    for event in events {
        match event {
            ProviderEvent::TextDelta { text: delta } => {
                append_ordered_text(
                    &mut blocks,
                    &mut pending_kind,
                    &mut pending_text,
                    "text",
                    delta,
                    limits.maximum_block_bytes,
                );
            }
            ProviderEvent::ReasoningSummaryDelta { text: delta } => {
                append_ordered_text(
                    &mut blocks,
                    &mut pending_kind,
                    &mut pending_text,
                    "reasoning_summary",
                    delta,
                    limits.maximum_block_bytes,
                );
            }
            ProviderEvent::Citation { citation } => {
                flush_ordered_text(
                    &mut blocks,
                    &mut pending_kind,
                    &mut pending_text,
                    limits.maximum_block_bytes,
                );
                append_structured_block(
                    &mut blocks,
                    "citation",
                    json!({
                        "sourceUrl": citation.source_url(),
                        "title": citation.title(),
                        "outputItemId": citation.output_item_id(),
                        "outputIndex": citation.output_index(),
                        "contentIndex": citation.content_index(),
                        "startIndex": citation.start_index(),
                        "endIndex": citation.end_index(),
                    }),
                    limits.maximum_block_bytes,
                )?;
            }
            ProviderEvent::BuiltinToolCompleted { call_id, result } => {
                flush_ordered_text(
                    &mut blocks,
                    &mut pending_kind,
                    &mut pending_text,
                    limits.maximum_block_bytes,
                );
                append_structured_block(
                    &mut blocks,
                    "builtin_tool_result",
                    json!({"callId": call_id, "result": result}),
                    limits.maximum_block_bytes,
                )?;
            }
            _ => {}
        }
    }
    flush_ordered_text(
        &mut blocks,
        &mut pending_kind,
        &mut pending_text,
        limits.maximum_block_bytes,
    );
    let total_bytes = blocks
        .iter()
        .try_fold(0_usize, |total, block| total.checked_add(block.byte_count))
        .ok_or_else(|| AiError::InvalidInput("provider output too large".to_owned()))?;
    if total_bytes > limits.maximum_total_bytes {
        return Err(AiError::InvalidInput(
            "provider output exceeds persistence limits".to_owned(),
        ));
    }
    if blocks.is_empty() {
        blocks.push(RawBlock {
            kind: "metadata".to_owned(),
            value: json!({"status": "completed"}),
            preview_text: String::new(),
            byte_count: 22,
            line_count: 1,
        });
    }
    if blocks.len() > limits.maximum_blocks {
        return Err(AiError::InvalidInput(
            "provider output exceeds block-count limit".to_owned(),
        ));
    }
    Ok(blocks)
}

fn append_ordered_text(
    blocks: &mut Vec<RawBlock>,
    pending_kind: &mut Option<&'static str>,
    pending_text: &mut String,
    kind: &'static str,
    delta: &str,
    maximum_bytes: usize,
) {
    if pending_kind.is_some_and(|pending| pending != kind) {
        flush_ordered_text(blocks, pending_kind, pending_text, maximum_bytes);
    }
    *pending_kind = Some(kind);
    pending_text.push_str(delta);
}

fn flush_ordered_text(
    blocks: &mut Vec<RawBlock>,
    pending_kind: &mut Option<&'static str>,
    pending_text: &mut String,
    maximum_bytes: usize,
) {
    if let Some(kind) = pending_kind.take() {
        append_text_blocks(blocks, kind, pending_text, maximum_bytes);
        pending_text.clear();
    }
}

fn append_structured_block(
    blocks: &mut Vec<RawBlock>,
    kind: &str,
    value: serde_json::Value,
    maximum_bytes: usize,
) -> Result<(), AiError> {
    let encoded = serde_json::to_vec(&value).map_err(|_| AiError::ProviderFailed)?;
    if encoded.len() > maximum_bytes {
        return Err(AiError::InvalidInput(
            "structured provider output exceeds block limit".to_owned(),
        ));
    }
    blocks.push(RawBlock {
        kind: kind.to_owned(),
        preview_text: String::new(),
        value,
        byte_count: encoded.len(),
        line_count: 1,
    });
    Ok(())
}

fn append_text_blocks(blocks: &mut Vec<RawBlock>, kind: &str, value: &str, maximum_bytes: usize) {
    let mut remainder = value;
    while !remainder.is_empty() {
        let chunk = bounded_prefix(remainder, maximum_bytes);
        blocks.push(RawBlock {
            kind: kind.to_owned(),
            value: json!({"text": chunk}),
            preview_text: chunk.to_owned(),
            byte_count: chunk.len(),
            line_count: chunk.lines().count().max(1),
        });
        remainder = &remainder[chunk.len()..];
    }
}

pub(super) fn bounded_prefix(value: &str, maximum_bytes: usize) -> &str {
    if value.len() <= maximum_bytes {
        return value;
    }
    let mut end = maximum_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}
