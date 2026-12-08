//! Protocol endpoints, stream bounds, and user-visible notice constants for the
//! OpenAI Responses API adapter.

#[cfg(feature = "provider-openai-core")]
pub(super) const OPENAI_RESPONSES_ENDPOINT: &str = "https://api.openai.com/v1/responses";
#[cfg(feature = "provider-openai-core")]
pub(super) const OPENAI_FILES_ENDPOINT: &str = "https://api.openai.com/v1/files";
#[cfg(feature = "provider-xai-core")]
pub(super) const XAI_RESPONSES_ENDPOINT: &str = "https://api.x.ai/v1/responses";
pub(super) const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAXIMUM_RESPONSES_STREAM_EVENTS: usize = 65_536;
pub(super) const MAXIMUM_RESPONSES_TOOL_CALLS: usize = 64;
pub(super) const MAXIMUM_RESPONSES_VISIBLE_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "provider-openai-core")]
pub(super) const MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES: usize = 1024 * 1024;
#[cfg(feature = "provider-openai-core")]
pub(super) const MAXIMUM_FILE_DELETE_RESPONSE_BYTES: usize = 16 * 1024;

/// Appended when a response stopped at the output-token limit.
pub(super) const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more function-call requests.
pub(super) const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";
