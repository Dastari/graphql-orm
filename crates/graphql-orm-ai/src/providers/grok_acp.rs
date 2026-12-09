//! Narrow Grok ACP wire primitives, deliberately not an executable provider.
//!
//! SDK MCP requests must flow to the existing coordinator-owned dynamic-tool
//! responder. This module owns no process, credential, session cursor or tool
//! executor and grants no provider admission or application authority.

mod protocol;
mod sdk_broker;
mod usage;

pub(super) use protocol::MAX_SDK_CALLS;
pub use sdk_broker::{AiGrokAcpSdkBroker, AiGrokAcpSdkInbound};
pub use usage::AiGrokAcpUsage;
pub(super) use usage::MAX_USAGE_TOKENS;

#[cfg(test)]
mod tests_sdk_broker;
#[cfg(test)]
mod tests_usage;
