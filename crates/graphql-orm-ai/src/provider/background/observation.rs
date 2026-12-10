use serde::{Deserialize, Serialize};

#[cfg(feature = "provider-openai-core")]
use super::super::ProviderError;
use super::super::ProviderEvent;

/// Reviewed provider status for one exact background response retrieval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderBackgroundStatus {
    /// Provider has accepted the response but has not started processing.
    Queued,
    /// Provider is still processing the response.
    InProgress,
    /// Provider reports successful terminal completion.
    Completed,
    /// Provider reports terminal failure.
    Failed,
    /// Provider stopped before completing the requested response.
    Incomplete,
    /// Provider reports terminal cancellation.
    Cancelled,
}

impl ProviderBackgroundStatus {
    /// Returns whether the provider status is terminal.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Incomplete | Self::Cancelled
        )
    }
}

/// Authoritative token counters from a terminal background response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderBackgroundUsage {
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
}

impl ProviderBackgroundUsage {
    #[cfg(feature = "provider-openai-core")]
    pub(crate) const fn new(
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    ) -> Self {
        Self {
            input_tokens,
            output_tokens,
            cached_input_tokens,
        }
    }

    /// Provider-reported input tokens.
    pub const fn input_tokens(self) -> u64 {
        self.input_tokens
    }

    /// Provider-reported output tokens.
    pub const fn output_tokens(self) -> u64 {
        self.output_tokens
    }

    /// Provider-reported cached input tokens.
    pub const fn cached_input_tokens(self) -> u64 {
        self.cached_input_tokens
    }
}

/// Bounded normalized observation of one exact provider background response.
///
/// Visible events may contain protected model output and are intended only for
/// the trusted backend. This value proves neither current run-mutation
/// authority nor successful persistence. A terminal reconciler must bind it
/// to the durable retrieval claim, settle usage, reauthorize again, and commit
/// through a fenced generated-ORM transaction.
#[derive(Clone, PartialEq)]
pub struct ProviderBackgroundObservation {
    status: ProviderBackgroundStatus,
    events: Vec<ProviderEvent>,
    usage: Option<ProviderBackgroundUsage>,
}

impl ProviderBackgroundObservation {
    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn new(
        status: ProviderBackgroundStatus,
        events: Vec<ProviderEvent>,
        usage: Option<ProviderBackgroundUsage>,
    ) -> Result<Self, ProviderError> {
        if status.is_terminal() != usage.is_some()
            || (!matches!(status, ProviderBackgroundStatus::Completed) && !events.is_empty())
        {
            return Err(ProviderError::Rejected);
        }
        Ok(Self {
            status,
            events,
            usage,
        })
    }

    /// Exact reviewed provider status.
    pub const fn status(&self) -> ProviderBackgroundStatus {
        self.status
    }

    /// Bounded visible events for a completed response.
    ///
    /// Failed, incomplete, cancelled, and nonterminal observations expose no
    /// response output.
    pub fn events(&self) -> &[ProviderEvent] {
        &self.events
    }

    /// Authoritative provider usage for a terminal observation.
    pub const fn usage(&self) -> Option<ProviderBackgroundUsage> {
        self.usage
    }
}

impl std::fmt::Debug for ProviderBackgroundObservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderBackgroundObservation")
            .field("status", &self.status)
            .field("event_count", &self.events.len())
            .field("visible_content", &"[REDACTED]")
            .field("usage", &self.usage)
            .finish()
    }
}
