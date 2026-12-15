//! Typed inbound results and lifecycle states of the protocol actor.

use std::collections::BTreeSet;

use serde_json::Value;

use super::web_search::{AiCodexAppServerWebSearchAction, AiCodexAppServerWebSearchResult};
use crate::ProviderDynamicToolCall;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClientMethod {
    Initialize,
    ThreadStart,
    ThreadResume,
    ThreadDelete,
    ThreadList,
    TurnStart,
    TurnInterrupt,
}

#[derive(Clone)]
pub(super) struct ThreadAbsenceScanState {
    pub(super) target_fingerprint: String,
    pub(super) archived: bool,
    pub(super) next_cursor: Option<String>,
    pub(super) seen_cursor_fingerprints: BTreeSet<String>,
    pub(super) pages: usize,
    pub(super) records: usize,
    pub(super) awaiting_response: bool,
}

impl std::fmt::Debug for ThreadAbsenceScanState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ThreadAbsenceScanState")
            .field("target", &"<opaque-reference-fingerprint>")
            .field("archived", &self.archived)
            .field(
                "next_cursor",
                &self.next_cursor.as_ref().map(|_| "<opaque>"),
            )
            .field("seen_cursor_count", &self.seen_cursor_fingerprints.len())
            .field("pages", &self.pages)
            .field("records", &self.records)
            .field("awaiting_response", &self.awaiting_response)
            .finish()
    }
}

/// One strictly admitted inbound Codex app-server envelope.
///
/// The actor admits only responses correlated to one of its closed outbound
/// methods and the exact notification allowlist documented by
/// [`AiCodexAppServerProtocolActor`](super::AiCodexAppServerProtocolActor). Provider-specific payload normalization
/// remains the process implementation's responsibility.
#[derive(PartialEq)]
#[non_exhaustive]
pub enum AiCodexAppServerInbound {
    /// Successful response to one exact pending client request.
    Response {
        /// Exact JSON-RPC response ID.
        id: u64,
        /// Closed client method name associated with the response ID.
        method: &'static str,
        /// Allowlisted response fields after envelope validation.
        result: Value,
    },
    /// One bounded state-index page was validated and discarded; the actor is
    /// ready to encode the next page or archived partition request.
    ThreadAbsenceScanContinue,
    /// One reviewed read marker or one unknown informational notification was
    /// discarded. Adapters must
    /// produce no event or peer-liveness progress, and retain absolute deadlines.
    /// This is never usage, completion, approval, or evidence of no effect.
    IgnoredNotification,
    /// The exact protected cursor was observed in the provider state index.
    ///
    /// No provider thread metadata crosses the actor boundary.
    ThreadAbsenceTargetPresent,
    /// Both active and archived state-index partitions were exhausted without
    /// observing the exact protected cursor.
    ///
    /// This content-free outcome is the only index-based absence proof the
    /// process adapter may accept.
    ThreadAbsenceConfirmed,
    /// Exact allowlisted server notification.
    Notification {
        /// Allowlisted notification method.
        method: String,
        /// Allowlisted parameters after notification validation.
        params: Value,
    },
    /// Content-free notice that app-server reported remote control disabled
    /// during protocol initialization.
    ///
    /// The installation, server, environment, and timestamp fields are
    /// validated but deliberately not exposed through this boundary. This is
    /// protocol compatibility evidence only and grants no remote-control
    /// method or capability.
    RemoteControlDisabled,
    /// Content-free notice that app-server emitted one bounded non-fatal
    /// warning during the current correlated turn or retained resume, including
    /// a deprecation notice while the exact resume response is pending.
    ///
    /// The timestamp, optional thread reference, and warning text are
    /// validated and discarded inside the actor. No warning content or
    /// identifier crosses this boundary into events, logs, or model context.
    RuntimeWarning,
    /// Content-free lifecycle for one exact provider reasoning item.
    ///
    /// The actor accepts only an empty `content` and `summary` shape while
    /// reasoning summaries are disabled on the turn. The item identifier,
    /// payload, and timestamp are correlated and discarded inside the actor;
    /// hidden reasoning never crosses this boundary.
    ReasoningLifecycle {
        /// Whether this is the item start or terminal completion.
        completed: bool,
    },
    /// Exact native web-search item lifecycle admitted for the active turn.
    WebSearchLifecycle {
        /// Exact provider turn reference.
        turn_id: String,
        /// Opaque native web-search item/call identifier.
        call_id: String,
        /// Provider-authored action, available on completion when reported.
        action: Option<AiCodexAppServerWebSearchAction>,
        /// Bounded provider-authored query, absent on start and possibly empty
        /// on completion for non-search actions.
        query: Option<String>,
        /// Validated structured search results, empty on start, no matches, or
        /// when the provider reports only opaque forward-compatible results.
        results: Vec<AiCodexAppServerWebSearchResult>,
        /// Whether this is the terminal completion lifecycle.
        completed: bool,
    },
    /// Content-free retained-thread usage snapshot observed during an exact
    /// resume lifecycle.
    ///
    /// App-server may replay one cumulative snapshot while loading a thread.
    /// Its complete nonnegative generated shape and exact thread binding are
    /// validated, then all turn identifiers and token values are discarded so
    /// they cannot be charged again to the next run. On Codex versions that do
    /// not emit `thread/started` after `thread/resume`, this signal may complete
    /// only a typed resume after its exact correlated response is observed; it
    /// can never complete a new thread-start lifecycle.
    RetainedResumeUsageSnapshot,
    /// Exact experimental dynamic-tool server request matched to one offered
    /// definition. No other server request is admitted.
    DynamicToolCall {
        /// JSON-RPC request identifier to use only for the matching response.
        request_id: u64,
        /// Exact provider thread reference.
        thread_id: String,
        /// Exact active provider turn reference.
        turn_id: String,
        /// Schema-validated application-tool request.
        call: ProviderDynamicToolCall,
    },
    /// Offered, correlated tool request with schema-invalid model arguments.
    /// Only durable rejection is permitted; this variant cannot execute a tool.
    InvalidDynamicToolCall {
        /// JSON-RPC identifier for the matching safe correction response.
        request_id: u64,
        /// Exact provider thread reference.
        thread_id: String,
        /// Exact active turn reference.
        turn_id: String,
        /// Bounded rejected request; arguments are untrusted protected content.
        call: crate::ProviderInvalidDynamicToolCall,
    },
    /// Content-free lifecycle for one exact experimental dynamic-tool item.
    DynamicToolLifecycle {
        /// Exact provider turn reference.
        turn_id: String,
        /// Opaque dynamic-tool call/item identifier.
        call_id: String,
        /// Exact offered provider-facing tool name.
        provider_name: String,
        /// Whether this is the pre-execution start or terminal completion.
        completed: bool,
    },
}

impl std::fmt::Debug for AiCodexAppServerInbound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response { id, method, .. } => formatter
                .debug_struct("AiCodexAppServerInbound::Response")
                .field("id", id)
                .field("method", method)
                .field("result", &"<provider-content>")
                .finish(),
            Self::IgnoredNotification => {
                formatter.write_str("AiCodexAppServerInbound::IgnoredNotification")
            }
            Self::ThreadAbsenceScanContinue => {
                formatter.write_str("AiCodexAppServerInbound::ThreadAbsenceScanContinue")
            }
            Self::ThreadAbsenceTargetPresent => {
                formatter.write_str("AiCodexAppServerInbound::ThreadAbsenceTargetPresent")
            }
            Self::ThreadAbsenceConfirmed => {
                formatter.write_str("AiCodexAppServerInbound::ThreadAbsenceConfirmed")
            }
            Self::Notification { method, .. } => formatter
                .debug_struct("AiCodexAppServerInbound::Notification")
                .field("method", method)
                .field("params", &"<provider-content>")
                .finish(),
            Self::RemoteControlDisabled => {
                formatter.write_str("AiCodexAppServerInbound::RemoteControlDisabled")
            }
            Self::RuntimeWarning => formatter.write_str("AiCodexAppServerInbound::RuntimeWarning"),
            Self::ReasoningLifecycle { completed } => formatter
                .debug_struct("AiCodexAppServerInbound::ReasoningLifecycle")
                .field("completed", completed)
                .finish(),
            Self::WebSearchLifecycle {
                turn_id,
                call_id,
                action,
                query,
                results,
                completed,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::WebSearchLifecycle")
                .field("turn_id", turn_id)
                .field("call_id", call_id)
                .field("action_present", &action.is_some())
                .field("query_present", &query.is_some())
                .field("result_count", &results.len())
                .field("completed", completed)
                .finish(),
            Self::RetainedResumeUsageSnapshot => {
                formatter.write_str("AiCodexAppServerInbound::RetainedResumeUsageSnapshot")
            }
            Self::DynamicToolCall {
                request_id,
                thread_id,
                turn_id,
                call,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::DynamicToolCall")
                .field("request_id", request_id)
                .field("thread_id", thread_id)
                .field("turn_id", turn_id)
                .field("call", call)
                .finish(),
            Self::InvalidDynamicToolCall {
                request_id,
                thread_id,
                turn_id,
                call,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::InvalidDynamicToolCall")
                .field("request_id", request_id)
                .field("thread_id", thread_id)
                .field("turn_id", turn_id)
                .field("call", call)
                .finish(),
            Self::DynamicToolLifecycle {
                turn_id,
                call_id,
                provider_name,
                completed,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::DynamicToolLifecycle")
                .field("turn_id", turn_id)
                .field("call_id", call_id)
                .field("provider_name", provider_name)
                .field("completed", completed)
                .finish(),
        }
    }
}

/// Internal response/notification observation phase for one thread lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ThreadLifecyclePhase {
    Ready,
    AwaitingResponseAndStarted,
    AwaitingResponse,
    AwaitingStarted,
    Complete,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ThreadLifecycleOperation {
    Start,
    Resume,
}

pub(super) fn client_method_name(method: ClientMethod) -> &'static str {
    match method {
        ClientMethod::Initialize => "initialize",
        ClientMethod::ThreadStart => "thread/start",
        ClientMethod::ThreadResume => "thread/resume",
        ClientMethod::ThreadDelete => "thread/delete",
        ClientMethod::ThreadList => "thread/list",
        ClientMethod::TurnStart => "turn/start",
        ClientMethod::TurnInterrupt => "turn/interrupt",
    }
}
