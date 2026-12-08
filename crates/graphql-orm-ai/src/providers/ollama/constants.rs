//! Stream bounds, timeout limits, and user-visible notice constants for the
//! native Ollama chat adapter.

use std::time::Duration;

pub(super) const MAXIMUM_NDJSON_LINE_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAXIMUM_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Visible text, including an incomplete-answer notice. Text decoded from the
/// stream can never exceed the stream's own bound, so only a notice can reach
/// this one.
pub(super) const MAXIMUM_VISIBLE_TEXT_BYTES: usize = MAXIMUM_STREAM_BYTES;
/// Appended when a turn stopped at the output-token limit.
pub(super) const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more tool requests.
pub(super) const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";
pub(super) const DEFAULT_MAXIMUM_STREAM_CHUNKS: usize = 1_048_576;
pub(super) const MAXIMUM_SCHEMA_BYTES: usize = 1024 * 1024;
pub(super) const MAXIMUM_KEEP_ALIVE: Duration = Duration::from_secs(24 * 60 * 60);
