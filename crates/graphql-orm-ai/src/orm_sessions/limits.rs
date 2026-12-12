//! Bounded service limits for durable conversational sessions.

/// Service-side limits that are enforced even when callers bypass GraphQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSessionServiceLimits {
    /// Maximum UTF-8 bytes accepted for a title.
    pub maximum_title_bytes: usize,
    /// Maximum UTF-8 bytes accepted for one user message.
    pub maximum_message_bytes: usize,
    /// Maximum attachments accepted on one message.
    pub maximum_attachments: usize,
    /// Maximum protected preview size accepted for writes and reads.
    pub maximum_preview_bytes: usize,
}

impl Default for AiSessionServiceLimits {
    fn default() -> Self {
        Self {
            maximum_title_bytes: 256,
            maximum_message_bytes: 256 * 1024,
            maximum_attachments: 10,
            maximum_preview_bytes: 4 * 1024,
        }
    }
}
