use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use serde_json::{Value, json};
use tokio::io::AsyncWrite;

use super::constants::{
    ALL_THREAD_SOURCE_KINDS, MAXIMUM_FRAME_BYTES, MAXIMUM_TEXT_BYTES,
    MAXIMUM_THREAD_STATE_INDEX_PAGES, MAXIMUM_THREAD_STATE_INDEX_RECORDS, MAXIMUM_VERSION_BYTES,
    THREAD_STATE_INDEX_PAGE_SIZE, provider_timeout_error, valid_identifier, valid_reference,
    valid_version,
};
use super::process::IncompleteCodexDispatch;
#[cfg(doc)]
use super::protocol_wire::AiCodexAppServerInbound;
use super::protocol_wire::{
    ClientMethod, ThreadAbsenceScanState, ThreadLifecycleOperation, ThreadLifecyclePhase,
    closed_thread_config, developer_instructions_with_web_search_limit,
    initialization_capabilities, opaque_reference_fingerprint, write_turn_frame,
};
use super::registration::AiCodexAppServerBootstrapInstructions;
use super::schema_projection::project_codex_dynamic_tools;
use super::turn_input::{
    AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig,
};
use crate::entity_references::{ResolvedWrite, write_resolved_before};
use crate::provider::ModelToolOffer;
use crate::{ModelReasoningEffort, ModelToolDefinition, ModelWebSearchDomainPolicy, ProviderError};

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
/// requests and non-allowlisted notifications fail closed, except the optional
/// closed read-marker projection in [`Self::with_ignored_read_state_notifications`].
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

    /// Number of reviewed notifications discarded over this actor's lifetime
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

    pub(super) fn validate_thread_lifecycle_boundary(&self) -> Result<(), ProviderError> {
        if !self.initialization_complete
            || !self.pending.is_empty()
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::Ready | ThreadLifecyclePhase::Complete
            )
            || self.thread_lifecycle_operation.is_some()
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.deleting_thread_id.is_some()
            || self.turn_response_observed
            || self.turn_started_observed
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
            || !self.started_items.is_empty()
            || !self.completed_items.is_empty()
            || self.accepted_item_lifecycle_starts != 0
            || self.active_web_search_maximum_calls.is_some()
            || self.started_web_search_calls != 0
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    pub(super) fn begin_new_thread_lifecycle(&mut self) {
        self.active_thread_id = None;
        self.pending_start_warning_thread_id = None;
        self.thread_lifecycle_phase = ThreadLifecyclePhase::AwaitingResponseAndStarted;
        self.thread_lifecycle_operation = Some(ThreadLifecycleOperation::Start);
        self.retained_usage_snapshot_observed = false;
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
    }

    pub(super) fn begin_resume_lifecycle(&mut self, thread_id: &str) {
        self.active_thread_id = Some(thread_id.to_owned());
        self.pending_start_warning_thread_id = None;
        self.thread_lifecycle_phase = ThreadLifecyclePhase::AwaitingResponseAndStarted;
        self.thread_lifecycle_operation = Some(ThreadLifecycleOperation::Resume);
        self.retained_usage_snapshot_observed = false;
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
    }

    /// Encodes an ephemeral thread start with trusted instructions kept in the
    /// protocol's developer-instruction field.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid input, ID exhaustion, or
    /// frame-size overflow.
    pub fn start_fresh_thread(
        &mut self,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        self.validate_thread_lifecycle_boundary()?;
        if self.retained_model.is_some()
            || self.retained_reasoning_effort.is_some()
            || !self.dynamic_tools.is_empty()
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
        {
            return Err(ProviderError::Rejected);
        }
        let developer_instructions = developer_instructions_with_web_search_limit(
            (!input.instructions().is_empty()).then(|| input.instructions().join("\n\n")),
            input.web_search(),
        );
        let frame = self.request(
            ClientMethod::ThreadStart,
            "thread/start",
            json!({
                "model": input.model(),
                "developerInstructions": developer_instructions,
                "ephemeral": true,
                "approvalPolicy": "never",
                "sandbox": "read-only",
                "config": closed_thread_config(input.web_search()),
            }),
        )?;
        self.begin_new_thread_lifecycle();
        self.retained_reasoning_effort = Some(input.reasoning_effort());
        self.thread_web_search_domain_policy = input
            .web_search()
            .map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        Ok(frame)
    }

    /// Creates a durable empty thread before any business content is sent.
    ///
    /// The caller must durably protect and bind the returned thread cursor
    /// before calling [`Self::start_turn`]. Only the supplied immutable static
    /// bootstrap may enter `developerInstructions`; no request-local or user
    /// content is included. Reviewed dynamic-tool definitions may be installed
    /// because app-server cannot add them at resume time.
    pub fn start_persistent_empty_thread(
        &mut self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: &[ModelToolDefinition],
    ) -> Result<Vec<u8>, ProviderError> {
        self.start_persistent_empty_thread_with_web_search(
            model,
            reasoning_effort,
            bootstrap,
            dynamic_tools,
            None,
        )
    }

    /// Creates a durable empty thread with one request-authorized native
    /// web-search configuration.
    ///
    /// Search remains disabled when `web_search` is `None`. The supplied
    /// domain policy and call ceiling are frozen into the thread and must
    /// match every retained turn on that cursor. The ceiling is also included
    /// in trusted developer instructions while the actor independently
    /// enforces it.
    pub fn start_persistent_empty_thread_with_web_search(
        &mut self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: &[ModelToolDefinition],
        web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if !valid_identifier(model)
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Ready
            || self.active_thread_id.is_some()
            || self.retained_model.is_some()
            || self.retained_reasoning_effort.is_some()
            || self.retained_bootstrap_fingerprint.is_some()
            || !self.dynamic_tools.is_empty()
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
        {
            return Err(ProviderError::Rejected);
        }
        let projected_tools = project_codex_dynamic_tools(dynamic_tools)?;
        let mut params = json!({
            "model": model,
            "developerInstructions": developer_instructions_with_web_search_limit(
                bootstrap.joined(),
                web_search,
            ),
            "ephemeral": false,
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "config": closed_thread_config(web_search),
        });
        if !projected_tools.protocol_values.is_empty() {
            let params = params.as_object_mut().ok_or(ProviderError::Rejected)?;
            params.insert(
                "dynamicTools".to_owned(),
                Value::Array(projected_tools.protocol_values),
            );
            params.insert("environments".to_owned(), Value::Array(Vec::new()));
        }
        let frame = self.request(ClientMethod::ThreadStart, "thread/start", params)?;
        self.begin_new_thread_lifecycle();
        self.retained_model = Some(model.to_owned());
        self.retained_reasoning_effort = Some(reasoning_effort);
        self.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        self.thread_web_search_domain_policy =
            web_search.map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            web_search.map(AiCodexAppServerWebSearchTurnConfig::maximum_calls);
        self.dynamic_tools = projected_tools.definitions;
        self.dynamic_tool_projection_fingerprints = projected_tools.fingerprints;
        Ok(frame)
    }

    /// Resumes one exact protected thread cursor with immutable model and
    /// trusted instruction overrides.
    ///
    /// Dynamic definitions are installed only in the local protocol guard so
    /// later server requests can be matched to the binding's already-frozen
    /// tool/policy fingerprint. The current app-server resume method has no
    /// dynamic-tools field and therefore cannot change the provider-retained
    /// definition set.
    pub fn resume_thread(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        self.validate_thread_lifecycle_boundary()?;
        let input_instruction_fingerprint = input.instruction_fingerprint()?;
        let has_bound_retained_state = self.retained_model.is_some();
        if cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::Ready => self.active_thread_id.is_some(),
                ThreadLifecyclePhase::Complete => {
                    self.retained_model.is_none()
                        || self.active_thread_id.as_deref()
                            != Some(cursor.expose_to_provider_adapter())
                }
                _ => true,
            }
            || self
                .retained_model
                .as_deref()
                .is_some_and(|model| model != input.model())
            || self
                .retained_reasoning_effort
                .is_some_and(|effort| effort != input.reasoning_effort())
            || self
                .retained_bootstrap_fingerprint
                .as_deref()
                .is_some_and(|fingerprint| fingerprint != input_instruction_fingerprint.as_str())
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
            || (has_bound_retained_state
                && (self.thread_web_search_domain_policy
                    != input
                        .web_search()
                        .map(|search| search.domain_policy().clone())
                    || self.thread_web_search_maximum_calls
                        != input.web_search().map(|search| search.maximum_calls())))
        {
            return Err(ProviderError::Rejected);
        }
        let projected_tools = project_codex_dynamic_tools(input.tools())?;
        let developer_instructions = developer_instructions_with_web_search_limit(
            (!input.instructions().is_empty()).then(|| input.instructions().join("\n\n")),
            input.web_search(),
        );
        if self.retained_model.is_some()
            && (self.dynamic_tools != projected_tools.definitions
                || self.dynamic_tool_projection_fingerprints != projected_tools.fingerprints)
        {
            return Err(ProviderError::Rejected);
        }
        let mut params = json!({
            "threadId": cursor.expose_to_provider_adapter(),
            "model": input.model(),
            "developerInstructions": developer_instructions,
            "approvalPolicy": "never",
            "sandbox": "read-only",
        });
        params
            .as_object_mut()
            .ok_or(ProviderError::Rejected)?
            .insert(
                "config".to_owned(),
                closed_thread_config(input.web_search()),
            );
        let frame = self.request(ClientMethod::ThreadResume, "thread/resume", params)?;
        self.begin_resume_lifecycle(cursor.expose_to_provider_adapter());
        self.retained_model = Some(input.model().to_owned());
        self.retained_reasoning_effort = Some(input.reasoning_effort());
        self.retained_bootstrap_fingerprint = Some(input_instruction_fingerprint);
        self.thread_web_search_domain_policy = input
            .web_search()
            .map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        if !has_bound_retained_state {
            self.dynamic_tools = projected_tools.definitions;
            self.dynamic_tool_projection_fingerprints = projected_tools.fingerprints;
        }
        Ok(frame)
    }

    /// Deletes one exact protected thread cursor.
    pub fn delete_thread(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::Ready => self.active_thread_id.is_some(),
                ThreadLifecyclePhase::Complete => {
                    self.active_thread_id.as_deref() != Some(cursor.expose_to_provider_adapter())
                }
                _ => true,
            }
        {
            return Err(ProviderError::Rejected);
        }
        let frame = self.request(
            ClientMethod::ThreadDelete,
            "thread/delete",
            json!({"threadId": cursor.expose_to_provider_adapter()}),
        )?;
        self.thread_lifecycle_operation = None;
        self.deleting_thread_id = Some(cursor.expose_to_provider_adapter().to_owned());
        Ok(frame)
    }

    /// Starts a bounded, content-discarding scan of the complete provider
    /// state index for one exact protected thread cursor.
    ///
    /// The actor fixes `useStateDbOnly`, every source kind, stable creation
    /// ordering, the page size, both active and archived partitions, and the
    /// total page/record ceilings. Thread turns must be empty. Titles,
    /// previews, paths, and all other provider metadata are validated only as
    /// bounded frame content and discarded without crossing the actor
    /// boundary.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] unless the actor is initialized,
    /// idle, unbound, has no pending operation, and the cursor is the exact
    /// supported kind and a bounded provider reference.
    pub fn begin_thread_absence_confirmation(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if !self.initialization_complete
            || cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Ready
            || self.active_thread_id.is_some()
            || !self.pending.is_empty()
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
        {
            return Err(ProviderError::Rejected);
        }
        self.thread_absence_scan = Some(ThreadAbsenceScanState {
            target_fingerprint: opaque_reference_fingerprint(cursor.expose_to_provider_adapter()),
            archived: false,
            next_cursor: None,
            seen_cursor_fingerprints: BTreeSet::new(),
            pages: 0,
            records: 0,
            awaiting_response: false,
        });
        self.next_thread_absence_scan_request()
    }

    /// Encodes the next exact state-index page after a content-free
    /// [`AiCodexAppServerInbound::ThreadAbsenceScanContinue`] outcome.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for missing scan state, a pending
    /// response, repeated pagination cursor, or an exhausted bound.
    pub fn continue_thread_absence_confirmation(&mut self) -> Result<Vec<u8>, ProviderError> {
        self.next_thread_absence_scan_request()
    }

    pub(super) fn next_thread_absence_scan_request(&mut self) -> Result<Vec<u8>, ProviderError> {
        let (archived, cursor) = {
            let scan = self
                .thread_absence_scan
                .as_mut()
                .ok_or(ProviderError::Rejected)?;
            if scan.awaiting_response
                || scan.pages >= MAXIMUM_THREAD_STATE_INDEX_PAGES
                || scan.records > MAXIMUM_THREAD_STATE_INDEX_RECORDS
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(cursor) = scan.next_cursor.as_deref()
                && (!valid_reference(cursor)
                    || !scan
                        .seen_cursor_fingerprints
                        .insert(opaque_reference_fingerprint(cursor)))
            {
                return Err(ProviderError::Rejected);
            }
            scan.pages += 1;
            (scan.archived, scan.next_cursor.take())
        };
        let mut params = json!({
            "archived": archived,
            "limit": THREAD_STATE_INDEX_PAGE_SIZE,
            "sortDirection": "desc",
            "sortKey": "created_at",
            "sourceKinds": ALL_THREAD_SOURCE_KINDS,
            "useStateDbOnly": true,
        });
        if let Some(cursor) = cursor {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("cursor".to_owned(), Value::String(cursor));
        }
        let frame = self.request(ClientMethod::ThreadList, "thread/list", params)?;
        self.thread_absence_scan
            .as_mut()
            .ok_or(ProviderError::Rejected)?
            .awaiting_response = true;
        Ok(frame)
    }

    /// Encodes one ephemeral thread start with the exact reviewed dynamic
    /// tools from this turn.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an empty/duplicate tool set, invalid input,
    /// ID exhaustion, or frame-size overflow.
    pub fn start_dynamic_thread(
        &mut self,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        self.validate_thread_lifecycle_boundary()?;
        if self.retained_model.is_some()
            || self.retained_reasoning_effort.is_some()
            || input.tools().is_empty()
            || !self.dynamic_tools.is_empty()
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
        {
            return Err(ProviderError::Rejected);
        }
        let projected_tools = project_codex_dynamic_tools(input.tools())?;
        let developer_instructions = developer_instructions_with_web_search_limit(
            (!input.instructions().is_empty()).then(|| input.instructions().join("\n\n")),
            input.web_search(),
        );
        let frame = self.request(
            ClientMethod::ThreadStart,
            "thread/start",
            json!({
                "model": input.model(),
                "developerInstructions": developer_instructions,
                "ephemeral": true,
                "dynamicTools": projected_tools.protocol_values,
                "approvalPolicy": "never",
                "sandbox": "read-only",
                "config": closed_thread_config(input.web_search()),
                "environments": [],
            }),
        )?;
        self.begin_new_thread_lifecycle();
        self.retained_reasoning_effort = Some(input.reasoning_effort());
        self.thread_web_search_domain_policy = input
            .web_search()
            .map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        self.dynamic_tools = projected_tools.definitions;
        self.dynamic_tool_projection_fingerprints = projected_tools.fingerprints;
        Ok(frame)
    }

    /// Encodes the only allowed successful response to an admitted dynamic
    /// tool request.
    ///
    /// Sends the exact authorized JSON text and any SDK-verified images as separate typed content
    /// items. Images use inline verified bytes; this path accepts no source URL/path or audio.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an unknown/swapped request, oversized output,
    /// or frame-size overflow.
    pub fn dynamic_tool_response(
        &mut self,
        request_id: u64,
        result: &crate::ProviderDynamicToolResult,
    ) -> Result<Vec<u8>, ProviderError> {
        let Some((call_id, tool_id)) = self.pending_dynamic_requests.remove(&request_id) else {
            return Err(ProviderError::Rejected);
        };
        if call_id != result.call_id() || tool_id != result.tool_id() {
            return Err(ProviderError::Rejected);
        }
        let text = serde_json::to_string(result.output()).map_err(|_| ProviderError::Rejected)?;
        if text.len() > MAXIMUM_TEXT_BYTES {
            return Err(ProviderError::Rejected);
        }
        let mut content = vec![json!({"type":"inputText","text":text})];
        for image in result.images() {
            content.push(json!({"type":"inputText","text":serde_json::to_string(&json!({
                "capturedObservation":true,"capturedAtMs":image.reference().captured_at_ms(),
                "actionExpiresAtMs":image.reference().action_expires_at_ms(),"retainedUntilMs":image.reference().retained_until_ms(),
                "actionEvidenceRenewed":false,"historicalCurrentFlagIsCaptureTimeOnly":true
            })).map_err(|_| ProviderError::Rejected)?}));
            let encoded = base64::engine::general_purpose::STANDARD.encode(image.bytes());
            content.push(json!({"type":"inputImage","imageUrl":format!("data:{};base64,{encoded}", image.reference().mime())}));
        }
        let frame = self.encode(json!({
            "id": request_id,
            "result": {
                "contentItems": content,
                "success": true,
            }
        }))?;
        let definition = self
            .dynamic_tools
            .values()
            .map(ModelToolOffer::definition)
            .find(|definition| definition.tool_id == tool_id)
            .ok_or(ProviderError::Rejected)?;
        if self
            .responded_dynamic_calls
            .insert(call_id, definition.provider_name.clone())
            .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(frame)
    }

    /// Acknowledges the exact dynamic-tool call selected by a marked
    /// host-owned readiness probe with one fixed content-free result.
    ///
    /// This method cannot acknowledge an ordinary turn, a different tool, or
    /// an already answered call. Its output is always `{"ready":true}` and
    /// therefore cannot carry application data or substitute for the
    /// coordinator-owned application-tool result path.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] unless the active turn was created
    /// by [`AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe`]
    /// and `request_id` names its exact expected pending tool call.
    pub fn dynamic_tool_readiness_response(
        &mut self,
        request_id: u64,
    ) -> Result<Vec<u8>, ProviderError> {
        let expected_tool_id = self
            .readiness_probe_tool_id
            .as_deref()
            .ok_or(ProviderError::Rejected)?;
        let (call_id, tool_id) = self
            .pending_dynamic_requests
            .get(&request_id)
            .filter(|(_, tool_id)| tool_id == expected_tool_id)
            .cloned()
            .ok_or(ProviderError::Rejected)?;
        let result = crate::ProviderDynamicToolResult::readiness_probe(call_id, tool_id);
        let frame = self.dynamic_tool_response(request_id, &result)?;
        self.readiness_probe_tool_id = None;
        Ok(frame)
    }

    /// Reports whether an exact retained cursor completed its resume
    /// lifecycle and may proceed to local turn preparation.
    ///
    /// A correlated `thread/resume` response alone is insufficient: the
    /// matching `thread/started` notification must also have arrived, unless
    /// the reviewed content-free retained-usage snapshot fallback completed
    /// the lifecycle. Hosts should keep reading strict actor input until this
    /// predicate becomes true before calling [`Self::start_turn`].
    #[must_use]
    pub fn retained_resume_ready(&self, cursor: &crate::AiProviderSessionCursor) -> bool {
        cursor.kind() == "codex.app_server.thread.v2"
            && self.active_thread_id.as_deref() == Some(cursor.expose_to_provider_adapter())
            && self.thread_lifecycle_phase == ThreadLifecyclePhase::Complete
            && (self.thread_lifecycle_operation.is_none()
                || (self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
                    && self.retained_usage_snapshot_observed))
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && self.deleting_thread_id.is_none()
            && !self.turn_response_observed
            && !self.turn_started_observed
    }

    /// Encodes text and SDK-verified original image input for an exact lifecycle-complete thread.
    ///
    /// Trusted instructions are deliberately not copied into the user input
    /// list. No arbitrary tool, path, source URL, skill, audio, environment, approval,
    /// sandbox, or generic JSON field can be supplied through this method.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid references/input, ID
    /// exhaustion, or frame-size overflow.
    pub fn start_turn(
        &mut self,
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        let input_instruction_fingerprint = input.instruction_fingerprint()?;
        let consumes_retained_resume_fallback = self.thread_lifecycle_phase
            == ThreadLifecyclePhase::Complete
            && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
            && self.retained_usage_snapshot_observed;
        let projected_tools = project_codex_dynamic_tools(input.tools())?;
        if !valid_reference(thread_id)
            || self.active_thread_id.as_deref() != Some(thread_id)
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || (self.thread_lifecycle_operation.is_some() && !consumes_retained_resume_fallback)
            || self
                .retained_model
                .as_deref()
                .is_some_and(|model| model != input.model())
            || self
                .retained_reasoning_effort
                .is_some_and(|effort| effort != input.reasoning_effort())
            || self
                .retained_bootstrap_fingerprint
                .as_deref()
                .is_some_and(|fingerprint| fingerprint != input_instruction_fingerprint)
            || self.dynamic_tools != projected_tools.definitions
            || self.dynamic_tool_projection_fingerprints != projected_tools.fingerprints
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.turn_response_observed
            || self.turn_started_observed
            || !self.started_items.is_empty()
            || !self.completed_items.is_empty()
            || self.accepted_item_lifecycle_starts != 0
            || self.readiness_probe_tool_id.is_some()
            || self.thread_web_search_domain_policy
                != input
                    .web_search()
                    .map(|search| search.domain_policy().clone())
            || self.thread_web_search_maximum_calls
                != input.web_search().map(|search| search.maximum_calls())
            || self.active_web_search_maximum_calls.is_some()
            || self.started_web_search_calls != 0
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut params = json!({
            "threadId": thread_id,
            "input": input.protocol_input()?,
            "summary": "none",
        });
        if let Some(effort) = input.reasoning_effort().wire_value() {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("effort".to_owned(), Value::String(effort.to_owned()));
        }
        if !input.tools().is_empty() {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("environments".to_owned(), Value::Array(Vec::new()));
        }
        let frame = self.request(ClientMethod::TurnStart, "turn/start", params)?;
        self.thread_lifecycle_operation = None;
        self.pending_turn_thread_id = Some(thread_id.to_owned());
        self.readiness_probe_tool_id = input.readiness_probe_tool_id.clone();
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
        self.active_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        self.started_web_search_calls = 0;
        Ok(frame)
    }

    /// Consumes one dispatch and writes its single `turn/start` frame.
    ///
    /// Acquire exclusive access to the child's stdin before calling. This method
    /// reauthorizes historical tool sources before writing. The freshness
    /// deadline and kill on an abandoned resolved write apply to the supplied
    /// writer. A queueing writer can complete before the actual pipe write.
    /// The host process and writer are trusted to discard buffered bytes on
    /// process termination. The marker frame is used if the resolved frame
    /// cannot fit or its freshness deadline passes before the write.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid turn state, invalid marker input,
    /// or a failed write. After a write failure or cancellation, the caller must
    /// discard the writer and process without flushing or issuing another request.
    pub async fn write_dispatch_turn(
        &mut self,
        thread_id: &str,
        dispatch: AiCodexAppServerDispatchTurn<'_>,
        writer: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<(), ProviderError> {
        dispatch.input().authorize_tool_source_delivery().await?;
        let marker = self.start_turn(thread_id, dispatch.input())?;
        if let (Some(delivery), Some(process)) = (dispatch.delivery, dispatch.process) {
            let deadline = delivery.deadline;
            if std::time::Instant::now() < deadline
                && let Ok(resolved) = delivery.encode(self, &dispatch.input, &marker)
            {
                let mut incomplete = IncompleteCodexDispatch(Some(process));
                match write_resolved_before(deadline, write_turn_frame(writer, &resolved)).await {
                    ResolvedWrite::Completed(Ok(())) => {
                        incomplete.0 = None;
                        return Ok(());
                    }
                    ResolvedWrite::Completed(Err(error)) => return Err(error),
                    ResolvedWrite::Abandoned => return Err(provider_timeout_error()),
                    ResolvedWrite::NotStarted => incomplete.0 = None,
                }
            }
        }
        write_turn_frame(writer, &marker).await
    }

    /// Encodes interruption for one exact active thread and turn.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid references, ID exhaustion,
    /// or frame-size overflow.
    pub fn interrupt_turn(
        &mut self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_reference(thread_id)
            || !valid_reference(turn_id)
            || self.active_thread_id.as_deref() != Some(thread_id)
            || self.active_turn_id.as_deref() != Some(turn_id)
        {
            return Err(ProviderError::InvalidRequest);
        }
        self.request(
            ClientMethod::TurnInterrupt,
            "turn/interrupt",
            json!({"threadId": thread_id, "turnId": turn_id}),
        )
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
