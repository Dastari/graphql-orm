//! Outbound thread start, resume, deletion and absence-scan requests.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::constants::{
    ALL_THREAD_SOURCE_KINDS, MAXIMUM_THREAD_STATE_INDEX_PAGES, MAXIMUM_THREAD_STATE_INDEX_RECORDS,
    THREAD_STATE_INDEX_PAGE_SIZE,
};
use super::launch_profile::AiCodexAppServerBootstrapInstructions;
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::protocol_types::{
    ClientMethod, ThreadAbsenceScanState, ThreadLifecycleOperation, ThreadLifecyclePhase,
};
use super::schema_projection::project_codex_dynamic_tools;
use super::turn_input::{AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig};
use super::validation::{opaque_reference_fingerprint, valid_identifier, valid_reference};
use super::web_search::{closed_thread_config, developer_instructions_with_web_search_limit};
use crate::{ModelReasoningEffort, ModelToolDefinition, ProviderError};

impl AiCodexAppServerProtocolActor {
    fn validate_thread_lifecycle_boundary(&self) -> Result<(), ProviderError> {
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

    fn begin_new_thread_lifecycle(&mut self) {
        self.active_thread_id = None;
        self.pending_start_warning_thread_id = None;
        self.thread_lifecycle_phase = ThreadLifecyclePhase::AwaitingResponseAndStarted;
        self.thread_lifecycle_operation = Some(ThreadLifecycleOperation::Start);
        self.retained_usage_snapshot_observed = false;
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
    }

    fn begin_resume_lifecycle(&mut self, thread_id: &str) {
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
    /// [`AiCodexAppServerInbound::ThreadAbsenceScanContinue`](super::AiCodexAppServerInbound::ThreadAbsenceScanContinue) outcome.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for missing scan state, a pending
    /// response, repeated pagination cursor, or an exhausted bound.
    pub fn continue_thread_absence_confirmation(&mut self) -> Result<Vec<u8>, ProviderError> {
        self.next_thread_absence_scan_request()
    }

    fn next_thread_absence_scan_request(&mut self) -> Result<Vec<u8>, ProviderError> {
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
}
