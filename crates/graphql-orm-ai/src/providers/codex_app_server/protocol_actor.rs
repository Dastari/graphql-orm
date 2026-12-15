//! Closed JSON-RPC actor state, initialization and request encoding.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::constants::{
    MAXIMUM_FRAME_BYTES, MAXIMUM_VERSION_BYTES, OPTED_OUT_NOTIFICATION_METHODS,
};
use super::protocol_types::{
    ClientMethod, ThreadAbsenceScanState, ThreadLifecycleOperation, ThreadLifecyclePhase,
};
use super::validation::{valid_identifier, valid_version};
use crate::provider::ModelToolOffer;
use crate::{ModelReasoningEffort, ModelWebSearchDomainPolicy, ProviderError};

/// Closed app-server JSON-RPC encoder/guard.
///
/// There is intentionally no generic request builder. The provider-specific
/// process actor may emit only the explicitly typed initialization, thread,
/// turn, interruption, deletion, and dynamic-tool response methods represented
/// here. Admitted server notifications require exact lifecycle correlation;
/// all notifications except the documented generic `warning` also require the
/// complete positive signed `emittedAtMs` envelope. Codex 0.148.0 declares
/// that timestamp optional for `warning`, and a present timestamp remains
/// strictly validated. Initialization
/// negotiates one fixed opt-out profile for unused thread, MCP, and account
/// notifications; those methods remain rejected if the server emits them,
/// except the explicitly opted-in closed read-marker projection.
/// Deletion uses only its exact correlated response. An ambiguous deletion
/// failure may be followed in a separate fresh actor by the exact bounded,
/// content-discarding active-and-archived state-index absence scan. A
/// documented generic `warning` is admitted only as a content-free,
/// exact-resume- or turn-correlated, flood-bounded control event. A warning
/// never advances resume readiness. Empty reasoning-item
/// lifecycles are admitted only as content-free signals while turn-level
/// reasoning summaries remain explicitly disabled. Typed `sleep` display items
/// retain exact turn/item lifecycle bounds without granting execution authority
/// or extending the provider turn deadline. All other server-initiated
/// requests fail closed. Unknown optional fields and unknown notifications are
/// dropped only when they are informational; see [`Self::accept`].
#[derive(Debug)]
pub struct AiCodexAppServerProtocolActor {
    pub(super) next_id: u64,
    pub(super) pending: BTreeMap<u64, ClientMethod>,
    pub(super) active_thread_id: Option<String>,
    pub(super) pending_start_warning_thread_id: Option<String>,
    pub(super) pending_turn_thread_id: Option<String>,
    pub(super) active_turn_id: Option<String>,
    pub(super) retained_model: Option<String>,
    pub(super) retained_reasoning_effort: Option<ModelReasoningEffort>,
    pub(super) retained_bootstrap_fingerprint: Option<String>,
    pub(super) thread_web_search_domain_policy: Option<ModelWebSearchDomainPolicy>,
    pub(super) thread_web_search_maximum_calls: Option<u64>,
    pub(super) active_web_search_maximum_calls: Option<u64>,
    pub(super) started_web_search_calls: u64,
    pub(super) dynamic_tools: BTreeMap<String, ModelToolOffer>,
    pub(super) dynamic_tool_projection_fingerprints: BTreeMap<String, String>,
    pub(super) pending_dynamic_requests: BTreeMap<u64, (String, String)>,
    pub(super) started_dynamic_calls: BTreeMap<String, String>,
    pub(super) responded_dynamic_calls: BTreeMap<String, String>,
    pub(super) readiness_probe_tool_id: Option<String>,
    pub(super) started_items: BTreeMap<String, String>,
    pub(super) started_item_timings: BTreeMap<String, i64>,
    pub(super) completed_items: BTreeMap<String, String>,
    pub(super) accepted_item_lifecycle_starts: usize,
    pub(super) initialization_complete: bool,
    pub(super) thread_lifecycle_phase: ThreadLifecyclePhase,
    pub(super) thread_lifecycle_operation: Option<ThreadLifecycleOperation>,
    pub(super) deleting_thread_id: Option<String>,
    pub(super) thread_absence_scan: Option<ThreadAbsenceScanState>,
    pub(super) retained_usage_snapshot_observed: bool,
    pub(super) turn_response_observed: bool,
    pub(super) turn_started_observed: bool,
    pub(super) remote_control_disabled_observed: bool,
    pub(super) runtime_warning_count: usize,
    pub(super) runtime_warning_bytes: usize,
    pub(super) maximum_frame_bytes: usize,
    pub(super) ignore_read_state_notifications: bool,
    pub(super) ignored_notification_count: u8,
    /// Unknown informational notifications dropped since the last turn ended.
    pub(super) unknown_notification_count: u16,
}

impl AiCodexAppServerProtocolActor {
    /// Creates a closed protocol actor with an exact inbound/outbound frame
    /// ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the ceiling is
    /// in `1..=16 MiB`.
    pub fn new(maximum_frame_bytes: usize) -> Result<Self, ProviderError> {
        if !(1..=MAXIMUM_FRAME_BYTES).contains(&maximum_frame_bytes) {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server frame limit".to_owned(),
            ));
        }
        Ok(Self {
            next_id: 1,
            pending: BTreeMap::new(),
            active_thread_id: None,
            pending_start_warning_thread_id: None,
            pending_turn_thread_id: None,
            active_turn_id: None,
            retained_model: None,
            retained_reasoning_effort: None,
            retained_bootstrap_fingerprint: None,
            thread_web_search_domain_policy: None,
            thread_web_search_maximum_calls: None,
            active_web_search_maximum_calls: None,
            started_web_search_calls: 0,
            dynamic_tools: BTreeMap::new(),
            dynamic_tool_projection_fingerprints: BTreeMap::new(),
            pending_dynamic_requests: BTreeMap::new(),
            started_dynamic_calls: BTreeMap::new(),
            responded_dynamic_calls: BTreeMap::new(),
            readiness_probe_tool_id: None,
            started_items: BTreeMap::new(),
            started_item_timings: BTreeMap::new(),
            completed_items: BTreeMap::new(),
            accepted_item_lifecycle_starts: 0,
            initialization_complete: false,
            thread_lifecycle_phase: ThreadLifecyclePhase::Ready,
            thread_lifecycle_operation: None,
            deleting_thread_id: None,
            thread_absence_scan: None,
            retained_usage_snapshot_observed: false,
            turn_response_observed: false,
            turn_started_observed: false,
            remote_control_disabled_observed: false,
            runtime_warning_count: 0,
            runtime_warning_bytes: 0,
            maximum_frame_bytes,
            ignore_read_state_notifications: false,
            ignored_notification_count: 0,
            unknown_notification_count: 0,
        })
    }

    /// Opts this actor into discarding only the reviewed closed
    /// `thread/readState/changed` payload on its fully bound current thread.
    ///
    /// Unknown methods, fields and marker kinds still fail closed. Cleanup and
    /// absence scans stay strict. The ignored projection has an additional 8 KiB
    /// ceiling, including whitespace. Initialization bytes are unchanged. At most
    /// 32 notifications may be ignored over the actor's lifetime; the next
    /// rejects. Adapters must discard `IgnoredNotification` without reporting
    /// progress or changing liveness, deadlines, budgets or replay decisions.
    #[must_use]
    pub fn with_ignored_read_state_notifications(mut self) -> Self {
        self.ignore_read_state_notifications = true;
        self
    }

    /// Number of reviewed read markers discarded over this actor's lifetime
    /// (bounded by 32). Rejections are not counted. No peer content is retained.
    #[must_use]
    pub fn ignored_notification_count(&self) -> u8 {
        self.ignored_notification_count
    }

    /// Encodes the one allowed stable protocol-initialization request.
    ///
    /// The actor always suppresses the exact thread-status, thread-settings,
    /// MCP-startup, and account-rate-limit notifications that this closed
    /// adapter does not consume. The host cannot alter that profile
    /// or suppress authoritative thread, turn, item, usage, dynamic-tool, or
    /// completion traffic.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid client identity, ID
    /// exhaustion, or frame-size overflow.
    pub fn initialize(
        &mut self,
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_identifier(client_name)
            || client_title.trim().is_empty()
            || client_title.len() > MAXIMUM_VERSION_BYTES
            || !valid_version(client_version)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server client identity".to_owned(),
            ));
        }
        self.request(
            ClientMethod::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "title": client_title,
                    "version": client_version,
                },
                "capabilities": initialization_capabilities(false),
            }),
        )
    }

    /// Encodes initialization with the experimental API capability required
    /// by app-server dynamic tools and the same closed notification profile.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid client identity, ID
    /// exhaustion, or frame-size overflow.
    pub fn initialize_with_dynamic_tools(
        &mut self,
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_identifier(client_name)
            || client_title.trim().is_empty()
            || client_title.len() > MAXIMUM_VERSION_BYTES
            || !valid_version(client_version)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server client identity".to_owned(),
            ));
        }
        self.request(
            ClientMethod::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "title": client_title,
                    "version": client_version,
                },
                "capabilities": initialization_capabilities(true),
            }),
        )
    }

    /// Encodes the one allowed post-initialization notification.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when the configured frame
    /// ceiling cannot contain the notification.
    pub fn initialized(&self) -> Result<Vec<u8>, ProviderError> {
        self.encode(json!({"method": "initialized", "params": {}}))
    }

    pub(super) fn request(
        &mut self,
        method: ClientMethod,
        name: &'static str,
        params: Value,
    ) -> Result<Vec<u8>, ProviderError> {
        let id = self.next_id;
        let next_id = self.next_id.checked_add(1).ok_or(ProviderError::Rejected)?;
        let encoded = self.encode(json!({"id": id, "method": name, "params": params}))?;
        if self.pending.insert(id, method).is_some() {
            return Err(ProviderError::Rejected);
        }
        self.next_id = next_id;
        Ok(encoded)
    }

    pub(super) fn encode(&self, value: Value) -> Result<Vec<u8>, ProviderError> {
        let mut encoded = serde_json::to_vec(&value).map_err(|_| ProviderError::InvalidRequest)?;
        encoded.push(b'\n');
        if encoded.len() > self.maximum_frame_bytes {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(encoded)
    }
}

fn initialization_capabilities(experimental_api: bool) -> Value {
    let mut capabilities = serde_json::Map::from_iter([(
        "optOutNotificationMethods".to_owned(),
        json!(OPTED_OUT_NOTIFICATION_METHODS),
    )]);
    if experimental_api {
        capabilities.insert("experimentalApi".to_owned(), Value::Bool(true));
    }
    Value::Object(capabilities)
}
