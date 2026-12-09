use std::collections::BTreeSet;

use crate::provider::ModelToolDefinition;

use super::types::{ModelConversationMessage, ModelConversationToolCall, ModelInputBlock};
use super::validation::valid_provider_reference;

const MAXIMUM_STATELESS_TOOL_RESULTS: usize = 256;

pub(super) fn valid_instructions(instructions: &[String]) -> bool {
    instructions.len() <= 32
        && instructions
            .iter()
            .all(|instruction| instruction.len() <= 1024 * 1024)
}

pub(super) fn validate_stateless_messages(
    messages: &[ModelConversationMessage],
    input: &[ModelInputBlock],
    tools: &[ModelToolDefinition],
) -> bool {
    if messages.len() < 2 || messages.len() > 256 || tools.is_empty() {
        return false;
    }
    let definitions = tools
        .iter()
        .map(|tool| {
            (
                tool.tool_id.as_str(),
                (tool.provider_name.as_str(), tool.fingerprint.as_str()),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut call_ids = BTreeSet::new();
    let mut pending: Vec<&ModelConversationToolCall> = Vec::new();
    let mut tool_result_count = 0_usize;
    let mut expecting_assistant = false;
    for (index, message) in messages.iter().enumerate() {
        match message {
            ModelConversationMessage::User { content }
                if index == 0
                    && !content.is_empty()
                    && content.len() <= 256
                    && content.iter().all(valid_stateless_user_block) =>
            {
                expecting_assistant = true;
            }
            ModelConversationMessage::Assistant {
                content,
                tool_calls,
            } if expecting_assistant
                && content.len() <= 16 * 1024 * 1024
                && !tool_calls.is_empty()
                && tool_calls.len() <= 64
                && tool_calls.iter().all(|call| {
                    definitions.get(call.tool_id.as_str()).is_some_and(
                        |(provider_name, fingerprint)| {
                            *provider_name == call.provider_name
                                && *fingerprint == call.tool_fingerprint
                                && valid_provider_reference(&call.call_id)
                                && call_ids.insert(call.call_id.as_str())
                                && call.arguments.is_object()
                                && serde_json::to_vec(&call.arguments)
                                    .is_ok_and(|encoded| encoded.len() <= 16 * 1024 * 1024)
                        },
                    )
                }) =>
            {
                pending = tool_calls.iter().collect();
                expecting_assistant = false;
            }
            ModelConversationMessage::Tool {
                call_id,
                tool_id,
                provider_name,
                output,
            } if !expecting_assistant && !pending.is_empty() => {
                let expected = pending.remove(0);
                if call_id != &expected.call_id
                    || tool_id != &expected.tool_id
                    || provider_name != &expected.provider_name
                    || serde_json::to_vec(output)
                        .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024)
                {
                    return false;
                }
                tool_result_count = match tool_result_count.checked_add(1) {
                    Some(count) if count <= MAXIMUM_STATELESS_TOOL_RESULTS => count,
                    _ => return false,
                };
                if pending.is_empty() {
                    expecting_assistant = true;
                }
            }
            _ => return false,
        }
    }
    if expecting_assistant || pending.is_empty() || input.len() != pending.len() {
        return false;
    }
    input.iter().zip(pending).all(|(block, expected)| {
        matches!(block, ModelInputBlock::ToolResult { call_id, tool_id, .. }
            if call_id == &expected.call_id && tool_id == &expected.tool_id)
    }) && tool_result_count.saturating_add(input.len()) <= MAXIMUM_STATELESS_TOOL_RESULTS
}

fn valid_stateless_user_block(block: &ModelInputBlock) -> bool {
    match block {
        ModelInputBlock::Text { text } => text.len() <= 16 * 1024 * 1024,
        ModelInputBlock::Json { value } => {
            serde_json::to_vec(value).is_ok_and(|encoded| encoded.len() <= 16 * 1024 * 1024)
        }
        ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => false,
    }
}
