//! Image reference extraction from tool output payloads.

use crate::{AiError, AiToolDescriptor, AiToolImageReference};

pub(super) fn extract_references(
    descriptor: &AiToolDescriptor,
    output: &serde_json::Value,
    now_ms: i128,
) -> Result<Vec<AiToolImageReference>, AiError> {
    extract_references_inner(
        descriptor,
        output,
        Some(i64::try_from(now_ms).map_err(|_| AiError::Forbidden)?),
    )
}

pub(super) fn extract_references_at_capture(
    descriptor: &AiToolDescriptor,
    output: &serde_json::Value,
) -> Result<Vec<AiToolImageReference>, AiError> {
    extract_references_inner(descriptor, output, None)
}

fn extract_references_inner(
    descriptor: &AiToolDescriptor,
    output: &serde_json::Value,
    now_ms: Option<i64>,
) -> Result<Vec<AiToolImageReference>, AiError> {
    let Some(policy) = &descriptor.result_media else {
        return Ok(Vec::new());
    };
    let mut images = Vec::new();
    for path in policy.object_paths() {
        let mut value = output.get("data").ok_or(AiError::Forbidden)?;
        for field in path {
            value = value.get(field).ok_or(AiError::Forbidden)?;
        }
        if value.is_null() {
            continue;
        }
        let at = now_ms
            .or_else(|| {
                value
                    .get(policy.fields().captured_at_ms())
                    .and_then(serde_json::Value::as_i64)
            })
            .unwrap_or(0);
        if let Some(image) =
            AiToolImageReference::from_output(value, policy.fields(), policy.limits(), at)?
        {
            if images
                .iter()
                .any(|existing: &AiToolImageReference| existing.reference() == image.reference())
            {
                return Err(AiError::Forbidden);
            }
            images.push(image);
        }
    }
    crate::tool_media::validate_image_reference_batch(&images, policy.limits())?;
    Ok(images)
}
