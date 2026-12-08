use std::path::{Component, Path};

use crate::harness_text::is_invalid_command_character;
use crate::{
    ModelContinuationMode, ModelInputBlock, ModelRequest, ProviderCapabilities, ProviderError,
};

use super::registration::AiLocalHarnessRegistration;

const MAXIMUM_ID_BYTES: usize = 200;

pub(super) fn validate_registered_request(
    registration: &AiLocalHarnessRegistration,
    request: &ModelRequest,
) -> Result<(), ProviderError> {
    request.validate()?;
    let capabilities = registration.capabilities();
    let invalid_continuation = match request.continuation_mode {
        ModelContinuationMode::ProviderRetained => {
            request.continuation.is_some()
                || !request.tools.is_empty()
                || request
                    .input
                    .iter()
                    .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
        }
        ModelContinuationMode::StatelessReplay => {
            !capabilities.stateless_continuation
                || (!request.tools.is_empty() && !capabilities.custom_tools)
        }
    };
    if request.model != registration.logical_model()
        || invalid_continuation
        || !request.builtin_tools.is_empty()
        || request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        || (request.output_schema.is_some() && !capabilities.structured_output)
        || request.maximum_output_tokens.is_none()
        || request.maximum_output_tokens.is_some_and(|requested| {
            capabilities
                .maximum_output_tokens
                .is_some_and(|maximum| requested > maximum)
        })
    {
        return Err(ProviderError::Unsupported);
    }
    Ok(())
}

pub(super) fn safe_capabilities(capabilities: &ProviderCapabilities) -> bool {
    capabilities.streaming
        && capabilities.local
        && !capabilities.image_input
        && !capabilities.file_input
        && capabilities.custom_tools == capabilities.stateless_continuation
        && (!capabilities.parallel_tool_calls || capabilities.custom_tools)
        && !capabilities.web_search
        && !capabilities.file_search
        && !capabilities.code_execution
        && !capabilities.image_generation
        && !capabilities.embeddings
        && !capabilities.background
        && !capabilities.provider_retained_continuation
        && capabilities
            .maximum_context_tokens
            .is_some_and(|value| value > 0)
        && capabilities
            .maximum_output_tokens
            .is_some_and(|value| value > 0)
}

pub(super) fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'/')
        })
}

pub(super) fn valid_event_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

pub(super) fn normal_absolute_path(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    !text.chars().any(is_invalid_command_character)
        && path.is_absolute()
        && path.components().all(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}
