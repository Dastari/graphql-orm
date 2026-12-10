//! Anthropic Messages API SSE event normalization, tool-call buffering,
//! usage accounting, and stream-error classification.

mod blocks;
mod dispatch;
mod helpers;
mod lifecycle;
mod types;

pub(super) use types::AnthropicEventNormalizer;
