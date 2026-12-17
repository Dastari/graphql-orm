//! Narrow Claude Code stream-json wire primitives, deliberately not an
//! executable provider.
//!
//! SDK MCP requests must flow to the existing coordinator-owned dynamic-tool
//! responder. This module owns no process, credential, session cursor, or tool
//! executor and grants no provider admission or application authority.

mod protocol;
mod sdk_mcp;
mod usage;

pub(super) use protocol::{
    BROKER_SERVER_NAME, MAX_FRAME_BYTES, MAX_FRAMES, MAX_SDK_CALLS, MAX_TOTAL_BYTES,
    broker_tool_name, classified, classify_protocol, identifier, rejected, strip_broker_tool_name,
};
pub use sdk_mcp::{AiClaudeCodeSdkBroker, AiClaudeCodeSdkInbound};
pub use usage::AiClaudeCodeUsage;
pub(super) use usage::{AssistantUsageTracker, MAX_USAGE_TOKENS, validate_stream_usage_object};

#[cfg(test)]
mod tests_sdk_mcp;
#[cfg(test)]
mod tests_usage;
