use serde_json::Value;

use crate::ProviderError;

pub(super) const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_DEFINITIONS: usize = 128;
pub(in crate::providers) const MAX_SDK_CALLS: usize = 4096;

pub(super) fn rejected() -> ProviderError {
    ProviderError::Classified(crate::AiProviderFailureCategory::ProtocolViolation)
}

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 200 && !value.chars().any(char::is_control)
}

pub(super) fn rpc_id(value: &Value) -> bool {
    value.as_u64().is_some() || value.as_str().is_some_and(identifier)
}
