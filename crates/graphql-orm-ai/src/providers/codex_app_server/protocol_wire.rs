use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::constants::{
    DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES, MAXIMUM_ITEM_TIMING_MS, MAXIMUM_TEXT_BYTES,
    OPTED_OUT_NOTIFICATION_METHODS, valid_reference,
};
#[cfg(doc)]
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::turn_input::AiCodexAppServerWebSearchTurnConfig;
use super::web_search::{AiCodexAppServerWebSearchAction, AiCodexAppServerWebSearchResult};
use crate::{ModelWebSearchDomainPolicy, ProviderDynamicToolCall, ProviderError};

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
/// [`AiCodexAppServerProtocolActor`]. Provider-specific payload normalization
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
        /// Bounded object result after envelope validation.
        result: Value,
    },
    /// One bounded state-index page was validated and discarded; the actor is
    /// ready to encode the next page or archived partition request.
    ThreadAbsenceScanContinue,
    /// One reviewed read-marker notification was discarded. Adapters must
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
        /// Bounded object parameters after notification validation.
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CodexAppServerNotificationEnvelope {
    pub(super) method: String,
    pub(super) params: Value,
    #[serde(default, rename = "emittedAtMs")]
    pub(super) emitted_at_ms: OptionalNotificationTimestamp,
}

impl CodexAppServerNotificationEnvelope {
    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        if self
            .emitted_at_ms
            .0
            .is_some_and(|emitted_at_ms| emitted_at_ms <= 0)
            || !self.params.is_object()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadStateChangedEnvelope {
    #[serde(rename = "method")]
    pub(super) _method: String,
    pub(super) params: ReadStateChangedParams,
    #[serde(default, rename = "emittedAtMs")]
    pub(super) _emitted_at_ms: OptionalNotificationTimestamp,
}

// Closed projection of the identical 0.165.0/0.166.0 read-marker schemas.
// References are display metadata, never lifecycle or execution evidence.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ReadStateChangedParams {
    pub(super) thread_id: String,
    pub(super) read_state: ReadState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ReadState {
    pub(super) revision: String,
    pub(super) first_unread: Option<UnreadPosition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "camelCase")]
pub(super) enum UnreadPosition {
    ThreadStart {},
    Turn {
        #[serde(rename = "turnId")]
        turn_id: String,
    },
}

#[derive(Default)]
pub(super) struct OptionalNotificationTimestamp(pub(super) Option<i64>);

impl<'de> Deserialize<'de> for OptionalNotificationTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        i64::deserialize(deserializer).map(|value| Self(Some(value)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct DisabledRemoteControlStatusParams {
    #[serde(rename = "status")]
    pub(super) _status: DisabledRemoteControlStatus,
    pub(super) server_name: String,
    pub(super) installation_id: String,
    #[serde(rename = "environmentId")]
    pub(super) _environment_id: (),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeprecationNoticeParams {
    pub(super) summary: String,
    pub(super) details: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct RuntimeWarningParams {
    pub(super) thread_id: Option<String>,
    pub(super) message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ThreadTokenUsageUpdatedParams {
    pub(super) thread_id: String,
    pub(super) turn_id: String,
    pub(super) token_usage: ThreadTokenUsage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ThreadTokenUsage {
    pub(super) last: TokenUsageBreakdown,
    pub(super) total: TokenUsageBreakdown,
    pub(super) model_context_window: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct TokenUsageBreakdown {
    pub(super) input_tokens: i64,
    pub(super) cached_input_tokens: i64,
    #[serde(default)]
    pub(super) cache_write_input_tokens: i64,
    pub(super) output_tokens: i64,
    pub(super) reasoning_output_tokens: i64,
    pub(super) total_tokens: i64,
}

impl TokenUsageBreakdown {
    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        if [
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
        .into_iter()
        .any(|value| value < 0)
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

pub(super) fn validate_thread_token_usage(
    params: &Value,
) -> Result<ThreadTokenUsageUpdatedParams, ProviderError> {
    let usage: ThreadTokenUsageUpdatedParams =
        serde_json::from_value(params.clone()).map_err(|_| ProviderError::Rejected)?;
    usage.token_usage.last.validate()?;
    usage.token_usage.total.validate()?;
    if !valid_reference(&usage.thread_id)
        || !valid_reference(&usage.turn_id)
        || usage
            .token_usage
            .model_context_window
            .is_some_and(|value| value < 0)
        || usage.token_usage.total.total_tokens < usage.token_usage.last.total_tokens
    {
        return Err(ProviderError::Rejected);
    }
    Ok(usage)
}

#[derive(Deserialize)]
pub(super) enum DisabledRemoteControlStatus {
    #[serde(rename = "disabled")]
    Disabled,
}

pub(super) fn direct_reference<'a>(value: &'a Value, key: &str) -> Result<&'a str, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

pub(super) fn validate_optional_reference(
    value: Option<&Value>,
) -> Result<Option<String>, ProviderError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if valid_reference(value) => Ok(Some(value.clone())),
        _ => Err(ProviderError::Rejected),
    }
}

pub(super) fn opaque_reference_fingerprint(value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/codex-app-server-opaque-reference/v1\0");
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value.as_bytes());
    hex::encode(digest.finalize())
}

pub(super) fn nested_reference<'a>(
    value: &'a Value,
    object_key: &str,
    value_key: &str,
) -> Result<&'a str, ProviderError> {
    value
        .get(object_key)
        .and_then(Value::as_object)
        .and_then(|object| object.get(value_key))
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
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

pub(super) fn allowed_notification(method: &str) -> bool {
    matches!(
        method,
        "thread/started"
            | "turn/started"
            | "item/started"
            | "item/completed"
            | "item/agentMessage/delta"
            | "thread/tokenUsage/updated"
            | "turn/completed"
    )
}

pub(super) fn initialization_capabilities(experimental_api: bool) -> Value {
    let mut capabilities = serde_json::Map::from_iter([(
        "optOutNotificationMethods".to_owned(),
        json!(OPTED_OUT_NOTIFICATION_METHODS),
    )]);
    if experimental_api {
        capabilities.insert("experimentalApi".to_owned(), Value::Bool(true));
    }
    Value::Object(capabilities)
}

pub(super) fn developer_instructions_with_web_search_limit(
    base: Option<String>,
    web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
) -> Value {
    let Some(web_search) = web_search else {
        return base.map_or(Value::Null, Value::String);
    };
    let limit = format!(
        "Hosted web search is limited to at most {} calls in each user turn. Stop searching and answer from the available evidence before reaching that limit.",
        web_search.maximum_calls()
    );
    Value::String(match base {
        Some(mut base) => {
            base.push_str("\n\n");
            base.push_str(&limit);
            base
        }
        None => limit,
    })
}

pub(super) fn closed_thread_config(
    web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
) -> Value {
    let mut config = serde_json::Map::new();
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        let enabled = *feature == "standalone_web_search" && web_search.is_some();
        config.insert(format!("features.{feature}"), Value::Bool(enabled));
    }
    config.insert("tools.update_plan.enabled".to_owned(), Value::Bool(false));
    config.insert(
        "web_search".to_owned(),
        Value::String(if web_search.is_some() {
            "live".to_owned()
        } else {
            "disabled".to_owned()
        }),
    );
    if let Some(AiCodexAppServerWebSearchTurnConfig {
        domain_policy: ModelWebSearchDomainPolicy::AllowedDomains { domains },
        ..
    }) = web_search
    {
        config.insert(
            "tools.web_search.allowed_domains".to_owned(),
            json!(domains),
        );
    }
    Value::Object(config)
}

/// Validates the optional nested timing Codex 0.166.0 added to lifecycle items.
///
/// Codex 0.165.0 and earlier omit both fields, and the generated 0.166.0 schema
/// still does not list them, so absence stays valid. When they are present:
///
/// - `item/started` carries a positive integer `startedAtMs`, and `completedAtMs`
///   is null or absent.
/// - `item/completed` carries both as positive integers, with `completedAtMs` no
///   earlier than `startedAtMs`.
/// - Both are at most [`MAXIMUM_ITEM_TIMING_MS`].
///
/// Returns the item's start time so the caller can require the completion to
/// report the same one the start did. The values are display metadata; admitting
/// them grants nothing and no deadline or budget reads them.
pub(super) fn validate_item_timing(
    method: &str,
    item: &serde_json::Map<String, Value>,
) -> Result<Option<i64>, ProviderError> {
    let timing = |value: &Value| {
        value
            .as_i64()
            .filter(|timing| (1..=MAXIMUM_ITEM_TIMING_MS).contains(timing))
            .ok_or(ProviderError::Rejected)
    };
    match (item.get("startedAtMs"), item.get("completedAtMs")) {
        (None, None) => Ok(None),
        (Some(started_at), None | Some(Value::Null)) if method == "item/started" => {
            timing(started_at).map(Some)
        }
        (Some(started_at), Some(completed_at)) if method == "item/completed" => {
            let started_at = timing(started_at)?;
            if timing(completed_at)? < started_at {
                return Err(ProviderError::Rejected);
            }
            Ok(Some(started_at))
        }
        _ => Err(ProviderError::Rejected),
    }
}

pub(super) async fn write_turn_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
) -> Result<(), ProviderError> {
    writer
        .write_all(frame)
        .await
        .map_err(|_| ProviderError::Unavailable)?;
    writer.flush().await.map_err(|_| ProviderError::Unavailable)
}

pub(super) fn project_turn_echoes(turn: &mut Value) {
    if let Some(items) = turn.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            project_user_message(item);
        }
    }
}

pub(super) fn project_thread_echoes(thread: &mut Value) {
    if let Some(thread) = thread.as_object_mut() {
        if let Some(preview) = thread.get_mut("preview") {
            *preview = Value::String(String::new());
        }
        if let Some(turns) = thread.get_mut("turns").and_then(Value::as_array_mut) {
            for turn in turns {
                project_turn_echoes(turn);
            }
        }
    }
}

pub(super) fn project_user_message(item: &mut Value) {
    if item.get("type").and_then(Value::as_str) == Some("userMessage")
        && let Some(item) = item.as_object_mut()
    {
        item.retain(|key, _| {
            matches!(
                key.as_str(),
                "type" | "id" | "startedAtMs" | "completedAtMs" | "content"
            )
        });
        if let Some(content) = item.get_mut("content") {
            *content = Value::Array(Vec::new());
        }
    }
}

pub(super) fn validate_allowed_notification(
    method: &str,
    params: &Value,
) -> Result<(), ProviderError> {
    let object = params.as_object().ok_or(ProviderError::Rejected)?;
    if matches!(method, "item/started" | "item/completed") {
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if object
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item_type = object
            .get("item")
            .and_then(Value::as_object)
            .and_then(|item| item.get("type"))
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if !matches!(item_type, "userMessage" | "agentMessage") {
            return Err(ProviderError::Rejected);
        }
    }
    if method == "item/agentMessage/delta"
        && object
            .get("delta")
            .and_then(Value::as_str)
            .is_none_or(|delta| delta.len() > MAXIMUM_TEXT_BYTES)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}
