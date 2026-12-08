//! Protocol stream bounds and user-visible notice constants for the Chat
//! Completions adapter.

pub(super) const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAXIMUM_STREAM_EVENTS: usize = 65_536;
pub(super) const MAXIMUM_TOOL_CALLS: usize = 64;
pub(super) const MAXIMUM_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAXIMUM_VISIBLE_TEXT_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAXIMUM_SCHEMA_BYTES: usize = 256 * 1024;
pub(super) const MAXIMUM_CALL_ID_BYTES: usize = 128;

/// Appended when a turn stopped at the output-token limit.
pub(super) const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more tool requests.
pub(super) const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";
