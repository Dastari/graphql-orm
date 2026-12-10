use std::fmt;

/// Reviewed OpenAI webhook event classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenAiWebhookEventKind {
    /// A background response completed and may be retrieved by a later worker.
    ResponseCompleted,
    /// A background response failed.
    ResponseFailed,
    /// A background response became incomplete.
    ResponseIncomplete,
    /// A background response was cancelled.
    ResponseCancelled,
    /// A validly signed event outside the supported background response set.
    Unsupported,
}

impl OpenAiWebhookEventKind {
    /// Stable content-free persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ResponseCompleted => "response_completed",
            Self::ResponseFailed => "response_failed",
            Self::ResponseIncomplete => "response_incomplete",
            Self::ResponseCancelled => "response_cancelled",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether this event names a terminal background response.
    pub const fn is_terminal_response(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Signature-verified, content-free OpenAI webhook envelope.
///
/// This value proves only that the exact bounded raw body passed OpenAI's
/// Standard Webhooks signature and replay-window checks for one configured
/// logical profile. It grants no run, attempt, budget, egress, response
/// retrieval, persistence, or completion authority. Event, response, and
/// profile identifiers remain sensitive operational metadata and are redacted
/// from `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenAiVerifiedWebhookEvent {
    pub(super) provider_profile_id: String,
    pub(super) provider_event_id: String,
    pub(super) event_kind: OpenAiWebhookEventKind,
    pub(super) provider_response_id: Option<String>,
    pub(super) provider_created_at: i64,
    pub(super) received_at: i64,
    pub(super) receipt_key: String,
    pub(super) receipt_id: uuid::Uuid,
}

impl OpenAiVerifiedWebhookEvent {
    /// Exact logical OpenAI profile whose signing secret verified the event.
    pub fn provider_profile_id(&self) -> &str {
        &self.provider_profile_id
    }

    /// Exact provider event identifier from the signed body.
    pub fn provider_event_id(&self) -> &str {
        &self.provider_event_id
    }

    /// Reviewed content-free event classification.
    pub const fn event_kind(&self) -> OpenAiWebhookEventKind {
        self.event_kind
    }

    /// Exact background response identifier for supported terminal events.
    pub fn provider_response_id(&self) -> Option<&str> {
        self.provider_response_id.as_deref()
    }

    /// Provider-declared event creation time as Unix seconds.
    pub const fn provider_created_at(&self) -> i64 {
        self.provider_created_at
    }

    /// Trusted local verification time as Unix seconds.
    pub const fn received_at(&self) -> i64 {
        self.received_at
    }

    pub(crate) fn receipt_key(&self) -> &str {
        &self.receipt_key
    }

    pub(crate) const fn receipt_id(&self) -> uuid::Uuid {
        self.receipt_id
    }
}

impl fmt::Debug for OpenAiVerifiedWebhookEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiVerifiedWebhookEvent")
            .field("provider_profile_id", &"[REDACTED]")
            .field("provider_event_id", &"[REDACTED]")
            .field("event_kind", &self.event_kind)
            .field("provider_response_id", &"[REDACTED]")
            .field("provider_created_at", &self.provider_created_at)
            .field("received_at", &self.received_at)
            .finish()
    }
}
