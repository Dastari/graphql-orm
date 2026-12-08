//! Protocol endpoints, stream bounds, and user-visible notice constants for the
//! native Anthropic Messages API adapter.

pub(super) const ANTHROPIC_MESSAGES_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
pub(super) const ANTHROPIC_API_VERSION: &str = "2023-06-01";
pub(super) const MAXIMUM_REQUEST_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAXIMUM_STREAM_EVENTS: usize = 65_536;
pub(super) const MAXIMUM_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAXIMUM_TOOL_CALLS: usize = 64;
pub(super) const MAXIMUM_VISIBLE_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// Appended when the turn stopped at the output-token limit.
pub(super) const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when the turn stopped because the context window was full.
pub(super) const CONTEXT_WINDOW_NOTICE: &str =
    "The response stopped because the model's context window was full, so it may be incomplete.";
/// Appended when the provider paused the turn before it finished.
pub(super) const PAUSED_TURN_NOTICE: &str = "The provider paused this turn before it finished, so the \
     response may be incomplete. Send a follow-up to continue.";
/// Appended when such a stop cut off one or more tool requests.
pub(super) const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";
