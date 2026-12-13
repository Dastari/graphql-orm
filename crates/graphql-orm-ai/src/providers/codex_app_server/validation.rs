//! Identifier, version and opaque-reference checks.

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::constants::{MAXIMUM_IDENTIFIER_BYTES, MAXIMUM_VERSION_BYTES};
use crate::ProviderError;

pub(super) fn direct_reference<'a>(value: &'a Value, key: &str) -> Result<&'a str, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

pub(super) fn validate_optional_reference(
    value: Option<&Value>,
) -> Result<Option<String>, ProviderError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if valid_reference(value) => Ok(Some(value.clone())),
        _ => Err(ProviderError::Rejected),
    }
}

pub(super) fn opaque_reference_fingerprint(value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/codex-app-server-opaque-reference/v1\0");
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value.as_bytes());
    hex::encode(digest.finalize())
}

pub(super) fn nested_reference<'a>(
    value: &'a Value,
    object_key: &str,
    value_key: &str,
) -> Result<&'a str, ProviderError> {
    value
        .get(object_key)
        .and_then(Value::as_object)
        .and_then(|object| object.get(value_key))
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

pub(super) fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_IDENTIFIER_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'/')
        })
}

pub(super) fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_VERSION_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
}

pub(super) fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && !value.bytes().any(|byte| byte.is_ascii_control())
}
