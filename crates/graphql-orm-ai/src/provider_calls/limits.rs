//! Bounds and egress requirements for provider calls and attachment resolution.

use std::collections::BTreeSet;

use crate::AiError;

pub(super) const MAXIMUM_PROVIDER_TRANSFERS: usize = 288;

/// Content-free exact conservative requirement for the final bound provider
/// request after continuation and provider projections are installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderEgressRequirement {
    /// Conservative final serialized bytes.
    pub bytes: u64,
    /// Deterministic conservative token ceiling.
    pub tokens: u64,
    /// Highest classifications represented by referenced sources.
    pub classifications: BTreeSet<crate::DataClassification>,
    /// Redacted stable source references; never source content.
    pub source_references: BTreeSet<(String, String)>,
}

/// Deployment-owned bounds for a single normalized provider stream.
///
/// Adjacent text, visible-summary, and same-call argument fragments share a
/// retained event up to the individual byte bound. The event count bounds this
/// retained representation; cumulative bytes still count every incoming frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderCallLimits {
    pub(super) maximum_events: usize,
    pub(super) maximum_event_bytes: usize,
    pub(super) maximum_total_event_bytes: usize,
    pub(super) maximum_tool_calls: usize,
    pub(super) maximum_builtin_tool_calls: usize,
}

impl AiProviderCallLimits {
    /// Creates validated provider-stream bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless event count is within
    /// `1..=65_536`, individual and total byte limits are positive, the total
    /// is at least the individual limit, and both are at most 64 MiB.
    pub fn new(
        maximum_events: usize,
        maximum_event_bytes: usize,
        maximum_total_event_bytes: usize,
    ) -> Result<Self, AiError> {
        const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
        if !(1..=65_536).contains(&maximum_events)
            || maximum_event_bytes == 0
            || maximum_event_bytes > MAXIMUM_BYTES
            || maximum_total_event_bytes < maximum_event_bytes
            || maximum_total_event_bytes > MAXIMUM_BYTES
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-call stream limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_events,
            maximum_event_bytes,
            maximum_total_event_bytes,
            maximum_tool_calls: 8,
            maximum_builtin_tool_calls: 8,
        })
    }

    /// Sets the maximum number of custom application-tool calls accepted in
    /// one provider turn.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is within
    /// `1..=1_024`. The final slot is reserved for a persisted, model-visible
    /// limit response so an inline provider can summarize without another tool.
    pub fn with_maximum_tool_calls(mut self, maximum_tool_calls: usize) -> Result<Self, AiError> {
        if !(1..=1_024).contains(&maximum_tool_calls) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-call tool limit".to_owned(),
            ));
        }
        self.maximum_tool_calls = maximum_tool_calls;
        Ok(self)
    }

    /// Maximum custom application-tool calls accepted in one provider turn.
    pub const fn maximum_tool_calls(self) -> usize {
        self.maximum_tool_calls
    }

    /// Sets the deployment maximum for provider-hosted tool calls in one turn.
    ///
    /// A request must carry an equal or narrower provider-enforced ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the limit is within
    /// `1..=64`.
    pub fn with_maximum_builtin_tool_calls(
        mut self,
        maximum_builtin_tool_calls: usize,
    ) -> Result<Self, AiError> {
        if !(1..=64).contains(&maximum_builtin_tool_calls) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-call built-in tool limit".to_owned(),
            ));
        }
        self.maximum_builtin_tool_calls = maximum_builtin_tool_calls;
        Ok(self)
    }

    /// Deployment maximum for provider-hosted tool calls in one turn.
    pub const fn maximum_builtin_tool_calls(self) -> usize {
        self.maximum_builtin_tool_calls
    }
}

/// Deployment raw-byte and cardinality limits for provider attachment reopening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderAttachmentResolutionLimits {
    pub(super) maximum_attachments: usize,
    pub(super) maximum_attachment_bytes: u64,
    pub(super) maximum_total_bytes: u64,
}

impl AiProviderAttachmentResolutionLimits {
    /// Creates validated resolver limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless attachment count is in
    /// `1..=32`, per-object bytes are in `1..=100 MiB`, total bytes are at
    /// least the object limit, and total bytes do not exceed 100 MiB.
    pub fn new(
        maximum_attachments: usize,
        maximum_attachment_bytes: u64,
        maximum_total_bytes: u64,
    ) -> Result<Self, AiError> {
        if !(1..=32).contains(&maximum_attachments)
            || !(1..=100 * 1024 * 1024).contains(&maximum_attachment_bytes)
            || maximum_total_bytes < maximum_attachment_bytes
            || maximum_total_bytes > 100 * 1024 * 1024
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider attachment resolution limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_attachments,
            maximum_attachment_bytes,
            maximum_total_bytes,
        })
    }

    /// Maximum exact attachment inputs in one turn.
    pub const fn maximum_attachments(self) -> usize {
        self.maximum_attachments
    }

    /// Maximum raw bytes reopened for one attachment.
    pub const fn maximum_attachment_bytes(self) -> u64 {
        self.maximum_attachment_bytes
    }

    /// Maximum combined raw bytes reopened for one turn.
    pub const fn maximum_total_bytes(self) -> u64 {
        self.maximum_total_bytes
    }
}

impl Default for AiProviderAttachmentResolutionLimits {
    fn default() -> Self {
        Self {
            maximum_attachments: 8,
            maximum_attachment_bytes: 25 * 1024 * 1024,
            maximum_total_bytes: 50 * 1024 * 1024,
        }
    }
}
