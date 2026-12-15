//! Inbound frame admission and response correlation.

use serde_json::{Value, json};

use super::constants::{
    DEPRECATION_NOTICE, MAXIMUM_TEXT_BLOCKS, MAXIMUM_THREAD_STATE_INDEX_RECORDS,
    REMOTE_CONTROL_STATUS_CHANGED, RUNTIME_WARNING, THREAD_STATE_INDEX_PAGE_SIZE,
    THREAD_TOKEN_USAGE_UPDATED,
};
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::protocol_envelopes::{
    CodexAppServerNotificationEnvelope, allowed_notification, project_message_lifecycle,
    project_thread_snapshot, project_turn_snapshot, validate_allowed_notification,
    validate_thread_token_usage,
};
use super::protocol_types::{
    AiCodexAppServerInbound, ClientMethod, ThreadLifecycleOperation, ThreadLifecyclePhase,
    client_method_name,
};
use super::validation::{
    direct_reference, nested_reference, opaque_reference_fingerprint, valid_reference,
    validate_optional_reference,
};
use crate::providers::harness_tolerance::tolerates_unknown_fields;
use crate::{ProviderDynamicToolCall, ProviderError};

impl AiCodexAppServerProtocolActor {
    /// Admits one exact bounded inbound response or allowlisted notification.
    ///
    /// Every server-initiated request, uncorrelated response, provider error,
    /// forbidden item kind, and non-empty reasoning content is rejected.
    ///
    /// An unknown optional field of a known notification or response is
    /// dropped when its name is informational. So is an unknown notification,
    /// reported as [`AiCodexAppServerInbound::IgnoredNotification`]. An unknown
    /// field or notification whose name describes an effect, a permission, a
    /// tool, a destination, a configuration change, accounting, a failure or a
    /// turn or item lifecycle is rejected. The notifications that
    /// initialization opts out of are rejected too, except the explicitly
    /// opted-in closed read marker (see
    /// [`Self::with_ignored_read_state_notifications`]).
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for every malformed, uncorrelated,
    /// unsupported, or oversized frame.
    pub fn accept(&mut self, frame: &[u8]) -> Result<AiCodexAppServerInbound, ProviderError> {
        if frame.is_empty() || frame.len() > self.maximum_frame_bytes {
            return Err(ProviderError::Rejected);
        }
        let value: Value = serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        let object = value.as_object().ok_or(ProviderError::Rejected)?;
        if object.contains_key("method") && object.contains_key("id") {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "id" | "method" | "params"))
                || object.get("method").and_then(Value::as_str) != Some("item/tool/call")
            {
                return Err(ProviderError::Rejected);
            }
            let request_id = object
                .get("id")
                .and_then(Value::as_u64)
                .ok_or(ProviderError::Rejected)?;
            let params = object
                .get("params")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?;
            if self.pending_dynamic_requests.contains_key(&request_id)
                || params.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "arguments" | "callId" | "namespace" | "threadId" | "tool" | "turnId"
                    )
                })
                || params
                    .get("namespace")
                    .is_some_and(|value| !value.is_null())
            {
                return Err(ProviderError::Rejected);
            }
            let call_id = params
                .get("callId")
                .and_then(Value::as_str)
                .filter(|value| valid_reference(value))
                .ok_or(ProviderError::Rejected)?;
            let thread_id = params
                .get("threadId")
                .and_then(Value::as_str)
                .filter(|value| valid_reference(value))
                .ok_or(ProviderError::Rejected)?;
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .filter(|value| valid_reference(value))
                .ok_or(ProviderError::Rejected)?;
            let tool_name = params
                .get("tool")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            let offer = self
                .dynamic_tools
                .get(tool_name)
                .ok_or(ProviderError::Rejected)?;
            if self.started_dynamic_calls.get(call_id).map(String::as_str) != Some(tool_name) {
                return Err(ProviderError::Rejected);
            }
            self.validate_active_turn(thread_id, turn_id)?;
            let arguments = params
                .get("arguments")
                .cloned()
                .ok_or(ProviderError::Rejected)?;
            let validator = offer.validator()?;
            let invalid_arguments = !arguments.is_object() || !validator.is_valid(&arguments);
            let inbound = if invalid_arguments {
                AiCodexAppServerInbound::InvalidDynamicToolCall {
                    request_id,
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    call: crate::ProviderInvalidDynamicToolCall::from_offer(
                        turn_id, call_id, offer, arguments,
                    )?,
                }
            } else {
                AiCodexAppServerInbound::DynamicToolCall {
                    request_id,
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    call: ProviderDynamicToolCall::from_offer(turn_id, call_id, offer, arguments)?,
                }
            };
            self.pending_dynamic_requests.insert(
                request_id,
                (call_id.to_owned(), offer.definition().tool_id.clone()),
            );
            return Ok(inbound);
        }
        if let Some(id) = object.get("id").and_then(Value::as_u64) {
            if object.contains_key("params")
                || !tolerates_unknown_fields(object, &["id", "result", "error"])
                || object.contains_key("result") == object.contains_key("error")
            {
                return Err(ProviderError::Rejected);
            }
            let method = self.pending.remove(&id).ok_or(ProviderError::Rejected)?;
            if object.contains_key("error") {
                return Err(ProviderError::Rejected);
            }
            let result = object
                .get("result")
                .filter(|result| result.is_object())
                .ok_or(ProviderError::Rejected)?;
            if let Some(inbound) = self.accept_correlated_response(method, result)? {
                return Ok(inbound);
            }
            let result = match method {
                ClientMethod::ThreadStart | ClientMethod::ThreadResume => {
                    project_thread_snapshot(result)
                }
                ClientMethod::TurnStart => json!({"turn": project_turn_snapshot(&result["turn"])}),
                ClientMethod::Initialize
                | ClientMethod::ThreadDelete
                | ClientMethod::TurnInterrupt => json!({}),
                // The state-index response always takes the typed path above.
                ClientMethod::ThreadList => return Err(ProviderError::Rejected),
            };
            return Ok(AiCodexAppServerInbound::Response {
                id,
                method: client_method_name(method),
                result,
            });
        }
        let notification: CodexAppServerNotificationEnvelope =
            serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        notification.validate()?;
        if self.ignore_read_state_notifications && notification.method == "thread/readState/changed"
        {
            return self.ignore_read_state_notification(frame);
        }
        if notification.method == REMOTE_CONTROL_STATUS_CHANGED {
            return self.accept_disabled_remote_control_status(notification);
        }
        if notification.method == DEPRECATION_NOTICE {
            return self.accept_deprecation_notice(notification);
        }
        if notification.method == RUNTIME_WARNING {
            return self.accept_runtime_warning(notification);
        }
        if !allowed_notification(&notification.method) {
            return self.ignore_unknown_notification(&notification, frame.len());
        }
        let method = notification.method.as_str();
        let params = notification.params;
        if method == THREAD_TOKEN_USAGE_UPDATED && self.active_turn_id.is_none() {
            return self.accept_retained_usage_snapshot(&params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params
                .get("item")
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                == Some("dynamicToolCall")
        {
            return self.accept_dynamic_tool_lifecycle(method, &params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params
                .get("item")
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                == Some("reasoning")
        {
            return self.accept_empty_reasoning_lifecycle(method, &params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params
                .get("item")
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                == Some("webSearch")
        {
            return self.accept_web_search_lifecycle(method, &params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params.pointer("/item/type").and_then(Value::as_str) == Some("sleep")
        {
            return self.accept_sleep_lifecycle(method, &params);
        }
        validate_allowed_notification(method, &params)?;
        self.accept_notification_binding(method, &params)?;
        if method == "turn/completed" {
            if (params.pointer("/turn/status").and_then(Value::as_str) == Some("completed")
                && self.started_items.values().any(|kind| kind == "sleep"))
                || !self.pending_dynamic_requests.is_empty()
                || !self.started_dynamic_calls.is_empty()
                || !self.responded_dynamic_calls.is_empty()
                || self.readiness_probe_tool_id.is_some()
                || self
                    .started_items
                    .values()
                    .any(|item_type| item_type == "webSearch")
            {
                return Err(ProviderError::Rejected);
            }
            if self.retained_model.is_none() {
                self.retained_reasoning_effort = None;
                self.thread_web_search_domain_policy = None;
                self.thread_web_search_maximum_calls = None;
                self.dynamic_tools.clear();
                self.dynamic_tool_projection_fingerprints.clear();
            }
            self.pending_turn_thread_id = None;
            self.active_turn_id = None;
            self.turn_response_observed = false;
            self.turn_started_observed = false;
            self.runtime_warning_count = 0;
            self.runtime_warning_bytes = 0;
            self.active_web_search_maximum_calls = None;
            self.started_web_search_calls = 0;
            self.started_items.clear();
            self.started_item_timings.clear();
            self.completed_items.clear();
            self.accepted_item_lifecycle_starts = 0;
            self.unknown_notification_count = 0;
        }
        let params = match method {
            "thread/started" => project_thread_snapshot(&params),
            "turn/started" | "turn/completed" => json!({
                "threadId": params["threadId"],
                "turn": project_turn_snapshot(&params["turn"]),
            }),
            "item/started" | "item/completed" => project_message_lifecycle(method, &params),
            "item/agentMessage/delta" => json!({
                "threadId": params["threadId"],
                "turnId": params["turnId"],
                "itemId": params["itemId"],
                "delta": params["delta"],
            }),
            THREAD_TOKEN_USAGE_UPDATED => validate_thread_token_usage(&params)?.project(),
            _ => return Err(ProviderError::Rejected),
        };
        Ok(AiCodexAppServerInbound::Notification {
            method: method.to_owned(),
            params,
        })
    }

    fn accept_correlated_response(
        &mut self,
        method: ClientMethod,
        result: &Value,
    ) -> Result<Option<AiCodexAppServerInbound>, ProviderError> {
        match method {
            ClientMethod::ThreadStart | ClientMethod::ThreadResume => {
                let thread_id = nested_reference(result, "thread", "id")?;
                if !matches!(
                    self.thread_lifecycle_phase,
                    ThreadLifecyclePhase::AwaitingResponseAndStarted
                        | ThreadLifecyclePhase::AwaitingResponse
                ) || self
                    .active_thread_id
                    .as_deref()
                    .is_some_and(|expected| expected != thread_id)
                    || self
                        .pending_start_warning_thread_id
                        .as_deref()
                        .is_some_and(|expected| expected != thread_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_thread_id = Some(thread_id.to_owned());
                self.pending_start_warning_thread_id = None;
                self.thread_lifecycle_phase = match self.thread_lifecycle_phase {
                    ThreadLifecyclePhase::AwaitingResponseAndStarted => {
                        if self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
                            && self.retained_usage_snapshot_observed
                        {
                            ThreadLifecyclePhase::Complete
                        } else {
                            ThreadLifecyclePhase::AwaitingStarted
                        }
                    }
                    ThreadLifecyclePhase::AwaitingResponse => {
                        self.thread_lifecycle_operation = None;
                        ThreadLifecyclePhase::Complete
                    }
                    _ => return Err(ProviderError::Rejected),
                };
            }
            ClientMethod::TurnStart => {
                let turn_id = nested_reference(result, "turn", "id")?;
                if self.turn_response_observed
                    || self.pending_turn_thread_id.as_deref() != self.active_thread_id.as_deref()
                    || self
                        .active_turn_id
                        .as_deref()
                        .is_some_and(|expected| expected != turn_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_turn_id = Some(turn_id.to_owned());
                self.turn_response_observed = true;
            }
            ClientMethod::Initialize => {
                self.initialization_complete = true;
            }
            ClientMethod::ThreadDelete => {
                let deleting_thread_id = self
                    .deleting_thread_id
                    .as_deref()
                    .ok_or(ProviderError::Rejected)?;
                if !result.as_object().is_some_and(serde_json::Map::is_empty)
                    || self
                        .active_thread_id
                        .as_deref()
                        .is_some_and(|thread_id| thread_id != deleting_thread_id)
                    || self.pending_turn_thread_id.is_some()
                    || self.active_turn_id.is_some()
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_thread_id = None;
                self.retained_model = None;
                self.retained_reasoning_effort = None;
                self.retained_bootstrap_fingerprint = None;
                self.thread_web_search_domain_policy = None;
                self.thread_web_search_maximum_calls = None;
                self.active_web_search_maximum_calls = None;
                self.started_web_search_calls = 0;
                self.dynamic_tools.clear();
                self.dynamic_tool_projection_fingerprints.clear();
                self.deleting_thread_id = None;
                self.thread_lifecycle_operation = None;
                self.thread_lifecycle_phase = ThreadLifecyclePhase::Deleted;
            }
            ClientMethod::ThreadList => {
                return self.accept_thread_absence_scan_page(result).map(Some);
            }
            ClientMethod::TurnInterrupt => {}
        }
        Ok(None)
    }

    fn accept_thread_absence_scan_page(
        &mut self,
        result: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let object = result.as_object().ok_or(ProviderError::Rejected)?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "backwardsCursor" | "data" | "nextCursor" | "readStates"
            )
        }) {
            return Err(ProviderError::Rejected);
        }
        validate_optional_reference(object.get("backwardsCursor"))?;
        let next_cursor = validate_optional_reference(object.get("nextCursor"))?;
        let data = object
            .get("data")
            .and_then(Value::as_array)
            .filter(|data| data.len() <= THREAD_STATE_INDEX_PAGE_SIZE)
            .ok_or(ProviderError::Rejected)?;
        if data.is_empty() && next_cursor.is_some() {
            return Err(ProviderError::Rejected);
        }

        let target_fingerprint = self
            .thread_absence_scan
            .as_ref()
            .filter(|scan| scan.awaiting_response)
            .map(|scan| scan.target_fingerprint.as_str())
            .ok_or(ProviderError::Rejected)?;
        // Real 0.165.0 and 0.166.0 pages carry per-thread read markers the generated
        // schema omits. Only the identities are read; the markers are discarded. A
        // marker naming the target counts as present, so it can never prove absence.
        let mut target_present = false;
        if let Some(read_states) = object.get("readStates") {
            let read_states = read_states
                .as_object()
                .filter(|read_states| read_states.len() <= THREAD_STATE_INDEX_PAGE_SIZE)
                .ok_or(ProviderError::Rejected)?;
            for (thread_id, read_state) in read_states {
                if !valid_reference(thread_id) || !read_state.is_object() {
                    return Err(ProviderError::Rejected);
                }
                target_present |= opaque_reference_fingerprint(thread_id) == target_fingerprint;
            }
        }
        for thread in data {
            let thread = thread.as_object().ok_or(ProviderError::Rejected)?;
            let thread_id = thread
                .get("id")
                .and_then(Value::as_str)
                .filter(|thread_id| valid_reference(thread_id))
                .ok_or(ProviderError::Rejected)?;
            if thread
                .get("turns")
                .and_then(Value::as_array)
                .is_none_or(|turns| !turns.is_empty())
            {
                return Err(ProviderError::Rejected);
            }
            target_present |= opaque_reference_fingerprint(thread_id) == target_fingerprint;
        }

        let scan = self
            .thread_absence_scan
            .as_mut()
            .ok_or(ProviderError::Rejected)?;
        scan.awaiting_response = false;
        scan.records = scan
            .records
            .checked_add(data.len())
            .filter(|records| *records <= MAXIMUM_THREAD_STATE_INDEX_RECORDS)
            .ok_or(ProviderError::Rejected)?;
        if target_present {
            self.thread_absence_scan = None;
            return Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent);
        }
        if let Some(next_cursor) = next_cursor {
            scan.next_cursor = Some(next_cursor);
            return Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue);
        }
        if !scan.archived {
            scan.archived = true;
            scan.next_cursor = None;
            scan.seen_cursor_fingerprints.clear();
            return Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue);
        }
        self.thread_absence_scan = None;
        Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed)
    }

    pub(super) fn accept_notification_binding(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<(), ProviderError> {
        match method {
            "thread/started" => {
                let thread_id = nested_reference(params, "thread", "id")?;
                let optional_late_resume_started = self.thread_lifecycle_phase
                    == ThreadLifecyclePhase::Complete
                    && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
                    && self.retained_usage_snapshot_observed;
                if !self.initialization_complete
                    || (!optional_late_resume_started
                        && !matches!(
                            self.thread_lifecycle_phase,
                            ThreadLifecyclePhase::AwaitingResponseAndStarted
                                | ThreadLifecyclePhase::AwaitingStarted
                        ))
                    || self.pending_turn_thread_id.is_some()
                    || self.active_turn_id.is_some()
                    || self
                        .pending
                        .values()
                        .any(|method| *method == ClientMethod::ThreadDelete)
                    || (!optional_late_resume_started
                        && self.thread_lifecycle_phase
                            == ThreadLifecyclePhase::AwaitingResponseAndStarted
                        && !self.pending.values().any(|method| {
                            matches!(
                                method,
                                ClientMethod::ThreadStart | ClientMethod::ThreadResume
                            )
                        }))
                    || self
                        .active_thread_id
                        .as_deref()
                        .is_some_and(|expected| expected != thread_id)
                    || self
                        .pending_start_warning_thread_id
                        .as_deref()
                        .is_some_and(|expected| expected != thread_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_thread_id = Some(thread_id.to_owned());
                self.pending_start_warning_thread_id = None;
                if optional_late_resume_started {
                    self.thread_lifecycle_operation = None;
                    return Ok(());
                }
                self.thread_lifecycle_phase = match self.thread_lifecycle_phase {
                    ThreadLifecyclePhase::AwaitingResponseAndStarted => {
                        ThreadLifecyclePhase::AwaitingResponse
                    }
                    ThreadLifecyclePhase::AwaitingStarted => {
                        self.thread_lifecycle_operation = None;
                        ThreadLifecyclePhase::Complete
                    }
                    _ => return Err(ProviderError::Rejected),
                };
            }
            "turn/started" => {
                let thread_id = direct_reference(params, "threadId")?;
                let turn_id = nested_reference(params, "turn", "id")?;
                if self.turn_started_observed
                    || self.pending_turn_thread_id.as_deref() != Some(thread_id)
                    || self.active_thread_id.as_deref() != Some(thread_id)
                    || (!self.turn_response_observed
                        && !self
                            .pending
                            .values()
                            .any(|method| *method == ClientMethod::TurnStart))
                    || self
                        .active_turn_id
                        .as_deref()
                        .is_some_and(|expected| expected != turn_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_turn_id = Some(turn_id.to_owned());
                self.turn_started_observed = true;
            }
            "turn/completed" => {
                let thread_id = direct_reference(params, "threadId")?;
                let turn_id = nested_reference(params, "turn", "id")?;
                if !self.turn_response_observed || !self.turn_started_observed {
                    return Err(ProviderError::Rejected);
                }
                self.validate_active_turn(thread_id, turn_id)?;
            }
            "item/started" | "item/completed" => {
                self.validate_active_turn(
                    direct_reference(params, "threadId")?,
                    direct_reference(params, "turnId")?,
                )?;
                let item = params
                    .get("item")
                    .and_then(Value::as_object)
                    .ok_or(ProviderError::Rejected)?;
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|value| valid_reference(value))
                    .ok_or(ProviderError::Rejected)?;
                let item_type = item
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                if method == "item/started" {
                    let reopens_completed_agent_message = item_type == "agentMessage"
                        && self.completed_items.get(item_id).map(String::as_str)
                            == Some("agentMessage");
                    if self.started_items.contains_key(item_id)
                        || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
                        || (self.completed_items.contains_key(item_id)
                            && !reopens_completed_agent_message)
                    {
                        return Err(ProviderError::Rejected);
                    }
                    if reopens_completed_agent_message {
                        self.completed_items.remove(item_id);
                    }
                    self.started_items
                        .insert(item_id.to_owned(), item_type.to_owned());
                    self.accepted_item_lifecycle_starts += 1;
                } else {
                    if self.started_items.get(item_id).map(String::as_str) != Some(item_type)
                        || self.completed_items.contains_key(item_id)
                    {
                        return Err(ProviderError::Rejected);
                    }
                    self.completed_items
                        .insert(item_id.to_owned(), item_type.to_owned());
                    self.started_items.remove(item_id);
                }
            }
            "item/agentMessage/delta" => {
                self.validate_active_turn(
                    direct_reference(params, "threadId")?,
                    direct_reference(params, "turnId")?,
                )?;
                let item_id = direct_reference(params, "itemId")?;
                if self.started_items.get(item_id).map(String::as_str) != Some("agentMessage") {
                    return Err(ProviderError::Rejected);
                }
            }
            THREAD_TOKEN_USAGE_UPDATED => {
                let usage = validate_thread_token_usage(params)?;
                self.validate_active_turn(&usage.thread_id, &usage.turn_id)?;
            }
            _ => return Err(ProviderError::Rejected),
        }
        Ok(())
    }

    pub(super) fn validate_active_turn(
        &self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<(), ProviderError> {
        if self.active_thread_id.as_deref() != Some(thread_id)
            || self.active_turn_id.as_deref() != Some(turn_id)
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || !self.turn_started_observed
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}
