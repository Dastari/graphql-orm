use crate::AiError;
use crate::harness_text::is_control_or_format;

use super::limits::{
    MAX_AI_HARNESS_DISPLAY_BYTES, MAX_AI_HARNESS_DRIVER_KIND_BYTES, MAX_AI_HARNESS_IDENTIFIER_BYTES,
};

pub(crate) fn validate_driver_kind(value: &str) -> Result<(), AiError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_AI_HARNESS_DRIVER_KIND_BYTES
        || !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        || !bytes
            .iter()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(AiError::InvalidInput(
            "invalid AI harness driver kind".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_instance_id(value: &str) -> Result<(), AiError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_AI_HARNESS_IDENTIFIER_BYTES
        || !bytes[0].is_ascii_alphanumeric()
        || value.contains("..")
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
    {
        return Err(AiError::InvalidInput(
            "invalid AI harness instance id".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_identifier(value: &str, field: &str) -> Result<(), AiError> {
    if value.trim().is_empty()
        || value != value.trim()
        || value.len() > MAX_AI_HARNESS_IDENTIFIER_BYTES
        || value.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}

pub(crate) fn validate_display_text(value: &str, field: &str) -> Result<(), AiError> {
    if value.trim().is_empty()
        || value.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || value.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}

pub(crate) fn validate_optional_display_text(
    value: Option<&str>,
    field: &str,
) -> Result<(), AiError> {
    if let Some(value) = value {
        validate_display_text(value, field)?;
    }
    Ok(())
}

pub(crate) fn validate_timestamp(timestamp: i64, field: &str) -> Result<(), AiError> {
    if timestamp < 0 {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}
