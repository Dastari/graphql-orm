use std::collections::BTreeSet;

use sha2::Digest;
use uuid::Uuid;

use crate::provider::{ModelBuiltinTool, ProviderError};

use super::stateless::{valid_instructions, validate_stateless_messages};
use super::types::{ModelContinuation, ModelContinuationMode, ModelInputBlock, ModelRequest};

pub(crate) fn native_approved_outcome_hash(value: &serde_json::Value) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Outcome {
        format_version: u32,
        kind: String,
        tool_call_id: Uuid,
        provider_call_id: String,
        tool_id: String,
        state: String,
        output: serde_json::Value,
    }
    let outcome: Outcome = serde_json::from_value(value.clone()).ok()?;
    if outcome.format_version != 1
        || outcome.kind != "FrameworkApprovedToolOutcome"
        || outcome.tool_call_id.is_nil()
        || !valid_provider_reference(&outcome.provider_call_id)
        || outcome.tool_id.trim().is_empty()
        || outcome.tool_id.len() > 200
        || !matches!(outcome.state.as_str(), "completed" | "execution_failed")
        || serde_json::to_vec(&outcome.output).map_or(true, |bytes| bytes.len() > 2 * 1024 * 1024)
    {
        return None;
    }
    Some(hex::encode(sha2::Sha256::digest(
        serde_json::to_vec(value).ok()?,
    )))
}

impl ModelRequest {
    pub(crate) fn native_approved_outcome_hash(&self) -> Option<String> {
        if !matches!(
            (&self.continuation_mode, &self.continuation),
            (
                ModelContinuationMode::ProviderRetained,
                Some(ModelContinuation::ProviderResponse { .. })
            )
        ) {
            return None;
        }
        let Some(ModelInputBlock::Json { value }) = self.input.first() else {
            return None;
        };
        if self.input[1..]
            .iter()
            .any(|block| !matches!(block, ModelInputBlock::Text { .. }))
        {
            return None;
        }
        native_approved_outcome_hash(value)
    }

    /// Validates bounded, provider-neutral request invariants.
    ///
    /// Provider adapters still apply their own capability and protocol limits.
    pub fn validate(&self) -> Result<(), ProviderError> {
        self.reasoning_summary.validate()?;
        if self.model.trim().is_empty() || self.model.len() > 200 {
            return Err(ProviderError::InvalidRequest);
        }
        if self.instructions.len() > 32
            || self
                .instructions
                .iter()
                .any(|instruction| instruction.len() > 1024 * 1024)
            || self.input.len() > 256
            || self.tools.len() > 128
            || self.builtin_tools.len() > 16
            || self
                .maximum_builtin_tool_calls
                .is_some_and(|calls| calls == 0 || calls > 64)
            || self
                .maximum_output_tokens
                .is_some_and(|tokens| tokens == 0 || tokens > u64::from(u32::MAX))
            || self.output_schema.as_ref().is_some_and(|schema| {
                !schema.is_object()
                    || serde_json::to_vec(schema)
                        .map_or(true, |encoded| encoded.len() > 1024 * 1024)
            })
        {
            return Err(ProviderError::InvalidRequest);
        }
        match (&self.continuation_mode, &self.continuation) {
            (
                ModelContinuationMode::ProviderRetained,
                Some(ModelContinuation::ProviderResponse { response_id }),
            ) if valid_provider_reference(response_id) => {}
            (ModelContinuationMode::ProviderRetained, None)
            | (ModelContinuationMode::StatelessReplay, None) => {}
            (
                ModelContinuationMode::StatelessReplay,
                Some(ModelContinuation::StatelessConversation {
                    instructions,
                    messages,
                }),
            ) if self.instructions.is_empty()
                && valid_instructions(instructions)
                && validate_stateless_messages(messages, &self.input, &self.tools) => {}
            _ => return Err(ProviderError::InvalidRequest),
        }
        let has_tool_results = self
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }));
        if has_tool_results != self.continuation.is_some()
            && self.native_approved_outcome_hash().is_none()
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut tool_result_call_ids = BTreeSet::new();
        let mut attachment_ids = BTreeSet::new();
        for block in &self.input {
            if matches!(block, ModelInputBlock::Text { text } if text.len() > 16 * 1024 * 1024)
                || matches!(block, ModelInputBlock::Json { value }
                    if serde_json::to_vec(value)
                        .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024))
            {
                return Err(ProviderError::InvalidRequest);
            }
            if let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = block
                && (!valid_provider_reference(call_id)
                    || tool_id.is_empty()
                    || tool_id.len() > 200
                    || !tool_result_call_ids.insert(call_id.as_str())
                    || serde_json::to_vec(output)
                        .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024))
            {
                return Err(ProviderError::InvalidRequest);
            }
            if let ModelInputBlock::Attachment {
                attachment_id,
                mime,
                byte_count,
                sha256,
            } = block
                && (Uuid::parse_str(attachment_id).is_err()
                    || !crate::valid_mime(mime)
                    || *byte_count == 0
                    || *byte_count > 100 * 1024 * 1024
                    || !crate::valid_sha256(sha256)
                    || !attachment_ids.insert(attachment_id.as_str()))
            {
                return Err(ProviderError::InvalidRequest);
            }
        }
        let mut provider_names = BTreeSet::new();
        let mut tool_ids = BTreeSet::new();
        for tool in &self.tools {
            tool.validate()?;
            if !provider_names.insert(tool.provider_name.as_str())
                || !tool_ids.insert(tool.tool_id.as_str())
            {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if self.continuation_mode == ModelContinuationMode::StatelessReplay
            && !self.tools.is_empty()
            && (self
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
                || !self.builtin_tools.is_empty()
                || self.output_schema.is_some())
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut builtin_kinds = BTreeSet::new();
        for builtin in &self.builtin_tools {
            let valid = match builtin {
                ModelBuiltinTool::WebSearch { domains } => {
                    builtin_kinds.insert("web_search") && domains.validate()
                }
                // A caller-authored provider store ID is not durable creation,
                // ownership, scope, retention, cost, or deletion authority.
                // Keep this legacy wire shape closed until it can be replaced
                // by a crate-authored logical reference resolved from the
                // complete provider-file lifecycle.
                ModelBuiltinTool::FileSearch { .. } => false,
                ModelBuiltinTool::CodeInterpreter => builtin_kinds.insert("code_interpreter"),
                ModelBuiltinTool::ImageGeneration => builtin_kinds.insert("image_generation"),
            };
            if !valid {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if self.builtin_tools.is_empty() != self.maximum_builtin_tool_calls.is_none() {
            return Err(ProviderError::InvalidRequest);
        }
        if self.serialized_metadata_bytes().is_none() {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(())
    }
}

pub(crate) fn valid_web_domain(value: &str) -> bool {
    let value = value.strip_prefix("*.").unwrap_or(value);
    !value.is_empty()
        && value.len() <= 253
        && !value.starts_with(['.', '-'])
        && !value.ends_with(['.', '-'])
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub(in crate::provider) fn valid_provider_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}
