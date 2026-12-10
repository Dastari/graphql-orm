//! Direct request input block encoding, attachment validation, and base64
//! data-URL serialization for the OpenAI Responses API.

use base64::Engine;
use serde_json::{Value, json};

use crate::{AiProviderAttachmentRequest, ModelInputBlock, ProviderError, ProviderRequestContext};

pub(super) struct EncodedRequestInput {
    pub(super) content: Vec<Value>,
    pub(super) tool_outputs: Vec<Value>,
}

pub(super) fn encode_request_input(
    blocks: &[ModelInputBlock],
    context: &ProviderRequestContext,
    references: &crate::ModelDispatchReferences,
) -> Result<EncodedRequestInput, ProviderError> {
    let mut content = Vec::with_capacity(blocks.len());
    let mut tool_outputs = Vec::new();
    let mut direct_input_bytes = 0_u64;
    for block in blocks {
        match block {
            ModelInputBlock::Text { text } => {
                content.push(json!({"type": "input_text", "text": text}));
            }
            ModelInputBlock::Json { value } => {
                content.push(json!({
                    "type": "input_text",
                    "text": references.wire_json(value).to_string()
                }));
            }
            ModelInputBlock::Attachment { mime, .. } => {
                let attachment_request = AiProviderAttachmentRequest::try_from(block)
                    .map_err(|_| ProviderError::InvalidRequest)?;
                let attachment = context.resolved_attachment(&attachment_request)?;
                let is_supported_image = matches!(
                    mime.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                );
                if mime.starts_with("image/") && !is_supported_image {
                    return Err(ProviderError::Unsupported);
                }
                if !mime.starts_with("image/")
                    && attachment_request.byte_count() >= 50 * 1024 * 1024
                {
                    return Err(ProviderError::Unsupported);
                }
                direct_input_bytes = direct_input_bytes
                    .checked_add(attachment_request.byte_count())
                    .ok_or(ProviderError::InvalidRequest)?;
                if direct_input_bytes > 50 * 1024 * 1024 {
                    return Err(ProviderError::Unsupported);
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(attachment.bytes());
                let data_url = format!("data:{mime};base64,{encoded}");
                if is_supported_image {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": data_url,
                        "detail": "auto"
                    }));
                } else {
                    content.push(json!({
                        "type": "input_file",
                        "filename": attachment.safe_filename(),
                        "file_data": data_url
                    }));
                }
            }
            ModelInputBlock::ToolResult {
                call_id, output, ..
            } => {
                tool_outputs.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output.to_string()
                }));
            }
        }
    }
    Ok(EncodedRequestInput {
        content,
        tool_outputs,
    })
}
