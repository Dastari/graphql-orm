use serde_json::Value;

use crate::{AiProviderFailureCategory as Failure, ProviderError};

pub(in crate::providers) const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub(in crate::providers) const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
pub(in crate::providers) const MAX_FRAMES: usize = 65_536;
pub(super) const MAX_DEFINITIONS: usize = 128;
pub(in crate::providers) const MAX_SDK_CALLS: usize = 4096;
pub(in crate::providers) const BROKER_SERVER_NAME: &str = "broker";
pub(in crate::providers) const BROKER_TOOL_PREFIX: &str = "mcp__broker__";

pub(in crate::providers) fn rejected() -> ProviderError {
    ProviderError::Classified(Failure::ProtocolViolation)
}

pub(in crate::providers) fn classified(category: Failure) -> ProviderError {
    ProviderError::Classified(category)
}

pub(in crate::providers) fn classify_protocol(
    error: ProviderError,
    category: Failure,
) -> ProviderError {
    if error.safe_category() == Failure::ProtocolViolation {
        classified(category)
    } else {
        error
    }
}

pub(in crate::providers) fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 200 && !value.chars().any(char::is_control)
}

pub(super) fn rpc_id(value: &Value) -> bool {
    value.as_u64().is_some() || value.as_str().is_some_and(identifier)
}

pub(in crate::providers) fn broker_tool_name(provider_name: &str) -> String {
    format!("{BROKER_TOOL_PREFIX}{provider_name}")
}

pub(in crate::providers) fn strip_broker_tool_name(name: &str) -> Option<&str> {
    name.strip_prefix(BROKER_TOOL_PREFIX)
        .filter(|stripped| !stripped.is_empty())
}
