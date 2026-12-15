use std::pin::Pin;

use futures::Stream;
use serde::{Deserialize, Serialize};

use super::{ProviderError, valid_provider_reference, valid_web_domain};

/// One bounded provider-authored inline citation.
///
/// Construction validates safe HTTPS display metadata and retains the exact
/// provider output-item/content span. This value is provenance metadata, not
/// proof that a source is trustworthy or that following its URL is safe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCitation {
    source_url: String,
    title: Option<String>,
    output_item_id: String,
    output_index: u32,
    content_index: u32,
    start_index: u32,
    end_index: u32,
}

impl ProviderCitation {
    /// Creates validated provider-authored citation metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for a non-HTTPS or malformed URL,
    /// unbounded/control-bearing title, malformed provider item reference, or
    /// an empty/reversed source span.
    pub fn new(
        source_url: String,
        title: Option<String>,
        output_item_id: String,
        output_index: u32,
        content_index: u32,
        start_index: u32,
        end_index: u32,
    ) -> Result<Self, ProviderError> {
        let citation = Self {
            source_url,
            title,
            output_item_id,
            output_index,
            content_index,
            start_index,
            end_index,
        };
        citation.validate()?;
        Ok(citation)
    }

    /// Validated HTTPS source URL.
    pub fn source_url(&self) -> &str {
        &self.source_url
    }

    /// Optional bounded display title.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Exact provider output item containing the annotated text.
    pub fn output_item_id(&self) -> &str {
        &self.output_item_id
    }

    /// Provider output-array index.
    pub const fn output_index(&self) -> u32 {
        self.output_index
    }

    /// Content-block index inside the provider output item.
    pub const fn content_index(&self) -> u32 {
        self.content_index
    }

    /// Provider-authored inclusive span start.
    pub const fn start_index(&self) -> u32 {
        self.start_index
    }

    /// Provider-authored exclusive span end.
    pub const fn end_index(&self) -> u32 {
        self.end_index
    }

    pub(crate) fn validate(&self) -> Result<(), ProviderError> {
        let Some(authority_and_path) = self.source_url.strip_prefix("https://") else {
            return Err(ProviderError::Rejected);
        };
        let authority = authority_and_path
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if self.source_url.len() > 8_192
            || authority.is_empty()
            || authority.starts_with("*.")
            || authority.contains('@')
            || authority.contains('\\')
            || !valid_web_domain(authority)
            || self.source_url.bytes().any(|byte| !byte.is_ascii_graphic())
            || !valid_provider_reference(&self.output_item_id)
            || self.start_index >= self.end_index
            || self.title.as_ref().is_some_and(|title| {
                title.trim().is_empty()
                    || title.len() > 4_096
                    || title.chars().any(char::is_control)
            })
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

/// Normalized provider event. Unknown provider events remain non-fatal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderEvent {
    /// Provider accepted/started a response.
    ResponseStarted {
        /// Provider response reference.
        response_id: Option<String>,
    },
    /// Visible text delta.
    TextDelta {
        /// Delta text.
        text: String,
    },
    /// Provider-supported visible reasoning summary; never hidden chain of thought.
    ReasoningSummaryDelta {
        /// Summary delta.
        text: String,
    },
    /// Custom tool call began.
    ToolCallStarted {
        /// Provider call ID.
        call_id: String,
        /// Stable local tool ID.
        tool_id: String,
    },
    /// Partial custom-tool arguments.
    ToolArgumentsDelta {
        /// Provider call ID.
        call_id: String,
        /// Partial serialized arguments.
        delta: String,
    },
    /// Provider completed a custom tool call request.
    ToolCallCompleted {
        /// Provider call ID.
        call_id: String,
        /// Complete parsed arguments.
        arguments: serde_json::Value,
    },
    /// Provider built-in started.
    BuiltinToolStarted {
        /// Provider call ID.
        call_id: String,
        /// Built-in kind.
        kind: String,
    },
    /// Provider built-in completed.
    BuiltinToolCompleted {
        /// Provider call ID.
        call_id: String,
        /// Redacted normalized result metadata.
        result: serde_json::Value,
    },
    /// Citation emitted by the provider.
    Citation {
        /// Validated provider-authored source and span metadata.
        citation: ProviderCitation,
    },
    /// Usage counters.
    Usage {
        /// Input tokens.
        input_tokens: u64,
        /// Output tokens.
        output_tokens: u64,
        /// Cached input tokens.
        cached_input_tokens: u64,
    },
    /// Successful completion.
    ResponseCompleted {
        /// Provider response reference.
        response_id: Option<String>,
    },
    /// Unknown forward-compatible event metadata.
    Unknown {
        /// Provider event type.
        event_type: String,
    },
}

#[cfg(feature = "local-harness")]
impl ProviderEvent {
    /// Serialized `type` of every event.
    pub(crate) const WIRE_TYPES: [&'static str; 12] = [
        "response_started",
        "text_delta",
        "reasoning_summary_delta",
        "tool_call_started",
        "tool_arguments_delta",
        "tool_call_completed",
        "builtin_tool_started",
        "builtin_tool_completed",
        "citation",
        "usage",
        "response_completed",
        "unknown",
    ];

    /// Fields of every event besides `type`, in the order of `WIRE_TYPES`. An
    /// unknown field of a known event follows the shared tolerance rule.
    pub(crate) const WIRE_FIELDS: [&'static [&'static str]; 12] = [
        &["response_id"],
        &["text"],
        &["text"],
        &["call_id", "tool_id"],
        &["call_id", "delta"],
        &["call_id", "arguments"],
        &["call_id", "kind"],
        &["call_id", "result"],
        &["citation"],
        &["input_tokens", "output_tokens", "cached_input_tokens"],
        &["response_id"],
        &["event_type"],
    ];

    /// Fields of a [`ProviderCitation`].
    pub(crate) const CITATION_FIELDS: [&'static str; 7] = [
        "source_url",
        "title",
        "output_item_id",
        "output_index",
        "content_index",
        "start_index",
        "end_index",
    ];
}

/// Provider event stream.
pub type ProviderEventStream =
    Pin<Box<dyn Stream<Item = Result<ProviderEvent, ProviderError>> + Send + 'static>>;

/// Content-free provider-call lifecycle phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderDispatchPhase {
    /// Complete request was prepared and validated locally.
    PreparedLocally,
    /// Adapter rejected before any transport dispatch.
    RejectedBeforeDispatch,
    /// Bytes may have crossed the provider transport boundary.
    Dispatched,
    /// Provider acknowledged the request.
    AcceptedByProvider,
    /// Provider response is streaming.
    Streaming,
    /// Provider response completed and usage can settle.
    Completed,
    /// Failure occurred after the request may have reached the provider.
    FailedAfterPossibleExecution,
}

/// Typed boundary outcome returned by an adapter instead of conflating local
/// rejection with possible provider execution.
pub enum AiProviderDispatchOutcome {
    /// Request definitely did not cross the dispatch boundary.
    RejectedBeforeDispatch(ProviderError),
    /// Request crossed the dispatch boundary and yielded a response stream.
    Dispatched(ProviderEventStream),
    /// Dispatch may have occurred but no stream could be returned.
    FailedAfterPossibleDispatch(ProviderError),
}

impl AiProviderDispatchOutcome {
    /// Current content-free lifecycle phase.
    pub const fn phase(&self) -> AiProviderDispatchPhase {
        match self {
            Self::RejectedBeforeDispatch(_) => AiProviderDispatchPhase::RejectedBeforeDispatch,
            Self::Dispatched(_) => AiProviderDispatchPhase::Dispatched,
            Self::FailedAfterPossibleDispatch(_) => {
                AiProviderDispatchPhase::FailedAfterPossibleExecution
            }
        }
    }
}

#[cfg(all(test, feature = "local-harness"))]
mod tests {
    use super::*;

    #[test]
    fn wire_types_name_every_event() {
        // A new variant must be added here and to `WIRE_TYPES`. Otherwise a
        // malformed event of that type could be dropped as an unknown one.
        let position = |event: &ProviderEvent| match event {
            ProviderEvent::ResponseStarted { .. } => 0,
            ProviderEvent::TextDelta { .. } => 1,
            ProviderEvent::ReasoningSummaryDelta { .. } => 2,
            ProviderEvent::ToolCallStarted { .. } => 3,
            ProviderEvent::ToolArgumentsDelta { .. } => 4,
            ProviderEvent::ToolCallCompleted { .. } => 5,
            ProviderEvent::BuiltinToolStarted { .. } => 6,
            ProviderEvent::BuiltinToolCompleted { .. } => 7,
            ProviderEvent::Citation { .. } => 8,
            ProviderEvent::Usage { .. } => 9,
            ProviderEvent::ResponseCompleted { .. } => 10,
            ProviderEvent::Unknown { .. } => 11,
        };
        for (index, wire_type) in ProviderEvent::WIRE_TYPES.into_iter().enumerate() {
            let event: ProviderEvent = serde_json::from_value(serde_json::json!({
                "type": wire_type,
                "response_id": null,
                "text": "",
                "call_id": "",
                "tool_id": "",
                "delta": "",
                "arguments": null,
                "kind": "",
                "result": null,
                "citation": {
                    "source_url": "https://example.com/",
                    "title": null,
                    "output_item_id": "item-1",
                    "output_index": 0,
                    "content_index": 0,
                    "start_index": 0,
                    "end_index": 1,
                },
                "input_tokens": 0,
                "output_tokens": 0,
                "cached_input_tokens": 0,
                "event_type": "",
            }))
            .unwrap_or_else(|error| panic!("{wire_type}: {error}"));
            assert_eq!(position(&event), index, "{wire_type}");
            // The field lists name exactly what each event carries.
            let serde_json::Value::Object(mut fields) =
                serde_json::to_value(&event).expect("event should encode")
            else {
                panic!("{wire_type} is an object");
            };
            fields.remove("type");
            let mut expected = ProviderEvent::WIRE_FIELDS[index].to_vec();
            expected.sort_unstable();
            assert_eq!(
                fields.keys().map(String::as_str).collect::<Vec<_>>(),
                expected,
                "{wire_type}"
            );
            if let Some(citation) = fields.get("citation") {
                let mut expected = ProviderEvent::CITATION_FIELDS.to_vec();
                expected.sort_unstable();
                assert_eq!(
                    citation
                        .as_object()
                        .expect("citation is an object")
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    expected
                );
            }
        }
    }
}
