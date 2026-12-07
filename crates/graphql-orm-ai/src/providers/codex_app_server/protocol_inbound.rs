use serde::Deserialize;
use serde_json::Value;

use super::constants::{
    DEPRECATION_NOTICE, MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW,
    MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES, MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW,
    MAXIMUM_TEXT_BLOCKS, MAXIMUM_THREAD_STATE_INDEX_RECORDS, MAXIMUM_WEB_SEARCH_FIELD_BYTES,
    REMOTE_CONTROL_STATUS_CHANGED, RUNTIME_WARNING, THREAD_STATE_INDEX_PAGE_SIZE,
    THREAD_TOKEN_USAGE_UPDATED, valid_identifier, valid_reference,
};
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::protocol_wire::{
    AiCodexAppServerInbound, ClientMethod, CodexAppServerNotificationEnvelope,
    DeprecationNoticeParams, DisabledRemoteControlStatusParams, ReadStateChangedEnvelope,
    RuntimeWarningParams, ThreadLifecycleOperation, ThreadLifecyclePhase, UnreadPosition,
    allowed_notification, client_method_name, direct_reference, nested_reference,
    opaque_reference_fingerprint, project_thread_echoes, project_turn_echoes, project_user_message,
    validate_allowed_notification, validate_item_timing, validate_optional_reference,
    validate_thread_token_usage,
};
use super::web_search::{parse_web_search_action, parse_web_search_results};
use crate::{ProviderDynamicToolCall, ProviderError};

impl AiCodexAppServerProtocolActor {
    /// Admits one exact bounded inbound response or allowlisted notification.
    ///
    /// Every server-initiated request, uncorrelated response, provider error,
    /// forbidden item kind, non-empty reasoning content, and unknown
    /// notification is rejected, except the explicitly opted-in closed read-marker
    /// projection (see [`Self::with_ignored_read_state_notifications`]).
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
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "id" | "result" | "error"))
                || object.contains_key("result") == object.contains_key("error")
            {
                return Err(ProviderError::Rejected);
            }
            let method = self.pending.remove(&id).ok_or(ProviderError::Rejected)?;
            if object.contains_key("error") {
                return Err(ProviderError::Rejected);
            }
            let mut result = object
                .get("result")
                .filter(|result| result.is_object())
                .cloned()
                .ok_or(ProviderError::Rejected)?;
            if let Some(inbound) = self.accept_correlated_response(method, &result)? {
                return Ok(inbound);
            }
            match method {
                ClientMethod::ThreadStart | ClientMethod::ThreadResume => {
                    if let Some(thread) = result.get_mut("thread") {
                        project_thread_echoes(thread);
                    }
                }
                ClientMethod::TurnStart => {
                    if let Some(turn) = result.get_mut("turn") {
                        project_turn_echoes(turn);
                    }
                }
                _ => {}
            }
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
        let method = Some(notification.method.as_str())
            .filter(|method| allowed_notification(method))
            .ok_or(ProviderError::Rejected)?;
        let mut params = notification.params;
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
        }
        match method {
            "item/started" | "item/completed" => {
                if let Some(item) = params.get_mut("item") {
                    project_user_message(item);
                }
            }
            "thread/started" => {
                if let Some(thread) = params.get_mut("thread") {
                    project_thread_echoes(thread);
                }
            }
            "turn/started" | "turn/completed" => {
                if let Some(turn) = params.get_mut("turn") {
                    project_turn_echoes(turn);
                }
            }
            _ => {}
        }
        Ok(AiCodexAppServerInbound::Notification {
            method: method.to_owned(),
            params,
        })
    }

    /// Validates an item's optional nested timing and binds its completion to the
    /// start time observed for the same item. See [`validate_item_timing`].
    fn bind_item_timing(
        &mut self,
        method: &str,
        item_id: &str,
        item: &serde_json::Map<String, Value>,
    ) -> Result<(), ProviderError> {
        let started_at = validate_item_timing(method, item)?;
        if method == "item/started" {
            if let Some(started_at) = started_at {
                self.started_item_timings
                    .insert(item_id.to_owned(), started_at);
            }
        } else if self.started_item_timings.remove(item_id) != started_at {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    fn ignore_read_state_notification(
        &mut self,
        frame: &[u8],
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        // Exact literal matching bounds and sanitizes the only logged method:
        // peer-provided names and params never reach tracing or stored state.
        if frame.len() > 8 * 1024
            || !self.initialization_complete
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || self.pending.values().any(|method| {
                matches!(
                    method,
                    ClientMethod::TurnInterrupt
                        | ClientMethod::ThreadDelete
                        | ClientMethod::ThreadList
                )
            })
            || self.ignored_notification_count >= 32
        {
            return Err(ProviderError::Rejected);
        }
        // Decode the original bytes into a closed typed envelope too: going
        // through Value alone would erase duplicate keys inside params.
        let envelope: ReadStateChangedEnvelope =
            serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        let params = envelope.params;
        if !valid_reference(&params.thread_id)
            || self.active_thread_id.as_deref() != Some(params.thread_id.as_str())
            || !valid_reference(&params.read_state.revision)
            || matches!(&params.read_state.first_unread,
                Some(UnreadPosition::Turn { turn_id }) if !valid_reference(turn_id))
        {
            return Err(ProviderError::Rejected);
        }
        self.ignored_notification_count += 1;
        tracing::warn!(
            method = "thread/readState/changed",
            "ignored Codex notification"
        );
        Ok(AiCodexAppServerInbound::IgnoredNotification)
    }

    fn accept_dynamic_tool_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        if self.dynamic_tools.is_empty() {
            return Err(ProviderError::Rejected);
        }
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if params.keys().any(|key| {
            !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp_key
        }) || params.get(timestamp_key).and_then(Value::as_i64).is_none()
        {
            return Err(ProviderError::Rejected);
        }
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
        self.validate_active_turn(thread_id, turn_id)?;
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if item.keys().any(|key| {
            !matches!(
                key.as_str(),
                "arguments"
                    | "completedAtMs"
                    | "contentItems"
                    | "durationMs"
                    | "id"
                    | "namespace"
                    | "startedAtMs"
                    | "status"
                    | "success"
                    | "tool"
                    | "type"
            )
        }) || item.get("type").and_then(Value::as_str) != Some("dynamicToolCall")
            || item.get("namespace").is_some_and(|value| !value.is_null())
        {
            return Err(ProviderError::Rejected);
        }
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        self.bind_item_timing(method, call_id, item)?;
        let provider_name = item
            .get("tool")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        self.dynamic_tools
            .get(provider_name)
            .ok_or(ProviderError::Rejected)?;
        // Lifecycle metadata is not an execution request. Schema-invalid model
        // arguments are routed by item/tool/call to durable rejection instead
        // of killing the provider turn before it can receive a correction.
        item.get("arguments").ok_or(ProviderError::Rejected)?;
        let completed = method == "item/completed";
        if completed {
            if item.get("status").and_then(Value::as_str) != Some("completed")
                || item.get("success").and_then(Value::as_bool) != Some(true)
                || self.started_dynamic_calls.get(call_id).map(String::as_str)
                    != Some(provider_name)
                || self.responded_dynamic_calls.remove(call_id).as_deref() != Some(provider_name)
            {
                return Err(ProviderError::Rejected);
            }
            self.started_dynamic_calls.remove(call_id);
        } else if item.get("status").and_then(Value::as_str) != Some("inProgress")
            || item.get("success").is_some_and(|value| !value.is_null())
            || item
                .get("contentItems")
                .is_some_and(|value| !value.is_null())
            || self
                .started_dynamic_calls
                .insert(call_id.to_owned(), provider_name.to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        let _ = thread_id;
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            turn_id: turn_id.to_owned(),
            call_id: call_id.to_owned(),
            provider_name: provider_name.to_owned(),
            completed,
        })
    }

    // Codex 0.156.1 SleepThreadItem is display-only metadata for interruptible
    // clock.sleep. Admitting this notification neither invokes a tool nor grants
    // execution authority. The process guard still owns the unchanged absolute
    // turn deadline and interruption; durationMs never creates a host-side wait.
    fn accept_sleep_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let object = params.as_object().ok_or(ProviderError::Rejected)?;
        let completed = method == "item/completed";
        let timestamp = if completed {
            "completedAtMs"
        } else {
            "startedAtMs"
        };
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp)
            || object
                .get(timestamp)
                .and_then(Value::as_i64)
                .is_none_or(|value| value <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct SleepItem {
            id: String,
            #[serde(rename = "type")]
            kind: SleepKind,
            #[serde(rename = "durationMs")]
            _duration_ms: u64,
            // Validated below by `bind_item_timing`, which also reads absence.
            #[serde(default, rename = "startedAtMs")]
            _started_at_ms: Option<Value>,
            #[serde(default, rename = "completedAtMs")]
            _completed_at_ms: Option<Value>,
        }
        #[derive(Deserialize)]
        enum SleepKind {
            #[serde(rename = "sleep")]
            Sleep,
        }
        let item: SleepItem =
            serde_json::from_value(object.get("item").cloned().ok_or(ProviderError::Rejected)?)
                .map_err(|_| ProviderError::Rejected)?;
        let SleepKind::Sleep = item.kind;
        if !valid_reference(&item.id) {
            return Err(ProviderError::Rejected);
        }
        self.bind_item_timing(
            method,
            &item.id,
            object
                .get("item")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?,
        )?;
        // Reuse exact turn/item identity and shared lifecycle flood accounting.
        self.accept_notification_binding(method, params)?;
        Ok(AiCodexAppServerInbound::Notification {
            method: method.to_owned(),
            params: params.clone(),
        })
    }

    fn accept_empty_reasoning_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if params.keys().any(|key| {
            !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp_key
        }) || params
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if item.keys().any(|key| {
            !matches!(
                key.as_str(),
                "completedAtMs" | "content" | "id" | "startedAtMs" | "summary" | "type"
            )
        }) || item.get("type").and_then(Value::as_str) != Some("reasoning")
            || item
                .get("content")
                .is_some_and(|content| content.as_array().is_none_or(|content| !content.is_empty()))
            || item
                .get("summary")
                .is_some_and(|summary| summary.as_array().is_none_or(|summary| !summary.is_empty()))
        {
            return Err(ProviderError::Rejected);
        }
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|item_id| valid_reference(item_id))
            .ok_or(ProviderError::Rejected)?;
        self.bind_item_timing(method, item_id, item)?;
        let completed = method == "item/completed";
        if completed {
            if self.started_items.remove(item_id).as_deref() != Some("reasoning")
                || self
                    .completed_items
                    .insert(item_id.to_owned(), "reasoning".to_owned())
                    .is_some()
            {
                return Err(ProviderError::Rejected);
            }
        } else if self.completed_items.contains_key(item_id)
            || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
            || self
                .started_items
                .insert(item_id.to_owned(), "reasoning".to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        } else {
            self.accepted_item_lifecycle_starts += 1;
        }
        Ok(AiCodexAppServerInbound::ReasoningLifecycle { completed })
    }

    fn accept_web_search_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let turn_id = direct_reference(params, "turnId")?.to_owned();
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if params.keys().any(|key| {
            !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp_key
        }) || params
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if item.keys().any(|key| {
            !matches!(
                key.as_str(),
                "action" | "completedAtMs" | "id" | "query" | "results" | "startedAtMs" | "type"
            )
        }) || item.get("type").and_then(Value::as_str) != Some("webSearch")
        {
            return Err(ProviderError::Rejected);
        }
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?
            .to_owned();
        self.bind_item_timing(method, &call_id, item)?;
        let completed = method == "item/completed";
        if !completed {
            let maximum_calls = self
                .active_web_search_maximum_calls
                .ok_or(ProviderError::Rejected)?;
            if item.get("action").is_some_and(|value| !value.is_null())
                || item.get("query").and_then(Value::as_str) != Some("")
                || item.get("results").is_some_and(|value| !value.is_null())
                || self.started_web_search_calls >= maximum_calls
                || self.completed_items.contains_key(&call_id)
                || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
                || self
                    .started_items
                    .insert(call_id.clone(), "webSearch".to_owned())
                    .is_some()
            {
                return Err(ProviderError::Rejected);
            }
            self.started_web_search_calls += 1;
            self.accepted_item_lifecycle_starts += 1;
            return Ok(AiCodexAppServerInbound::WebSearchLifecycle {
                turn_id,
                call_id,
                action: None,
                query: None,
                results: Vec::new(),
                completed: false,
            });
        }
        if self.started_items.remove(&call_id).as_deref() != Some("webSearch")
            || self
                .completed_items
                .insert(call_id.clone(), "webSearch".to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        let query = item
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| query.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !query.contains('\0'))
            .ok_or(ProviderError::Rejected)?
            .to_owned();
        let domain_policy = self
            .thread_web_search_domain_policy
            .as_ref()
            .ok_or(ProviderError::Rejected)?;
        let action = parse_web_search_action(item.get("action"), &query, domain_policy)?;
        let results = parse_web_search_results(item.get("results"), domain_policy)?;
        Ok(AiCodexAppServerInbound::WebSearchLifecycle {
            turn_id,
            call_id,
            action,
            query: Some(query),
            results,
            completed: true,
        })
    }

    fn accept_retained_usage_snapshot(
        &mut self,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let usage = validate_thread_token_usage(params)?;
        if !self.initialization_complete
            || self.retained_usage_snapshot_observed
            || self.thread_lifecycle_operation != Some(ThreadLifecycleOperation::Resume)
            || self.active_thread_id.as_deref() != Some(usage.thread_id.as_str())
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                    | ThreadLifecyclePhase::AwaitingResponse
                    | ThreadLifecyclePhase::AwaitingStarted
                    | ThreadLifecyclePhase::Complete
            )
        {
            return Err(ProviderError::Rejected);
        }
        self.retained_usage_snapshot_observed = true;
        if self.thread_lifecycle_phase == ThreadLifecyclePhase::AwaitingStarted
            && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
        {
            self.thread_lifecycle_phase = ThreadLifecyclePhase::Complete;
        }
        Ok(AiCodexAppServerInbound::RetainedResumeUsageSnapshot)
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

    fn accept_disabled_remote_control_status(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params: DisabledRemoteControlStatusParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        if notification.method != REMOTE_CONTROL_STATUS_CHANGED
            || !valid_identifier(&params.server_name)
            || !valid_identifier(&params.installation_id)
            || !self.initialization_complete
            || self.remote_control_disabled_observed
            || matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingStarted
                    | ThreadLifecyclePhase::Complete
                    | ThreadLifecyclePhase::Deleted
            )
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
        {
            return Err(ProviderError::Rejected);
        }
        self.remote_control_disabled_observed = true;
        Ok(AiCodexAppServerInbound::RemoteControlDisabled)
    }

    fn accept_deprecation_notice(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        // Codex 0.154 emits this unthreaded schema-defined notice before the
        // thread/resume response. Correlate it to that sole outstanding RPC;
        // it is never evidence that resume succeeded or any capability exists.
        let params: DeprecationNoticeParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        let details = params.details.as_deref().unwrap_or_default();
        let message_bytes = params
            .summary
            .len()
            .checked_add(details.len())
            .ok_or(ProviderError::Rejected)?;
        let next_bytes = self
            .runtime_warning_bytes
            .checked_add(message_bytes)
            .ok_or(ProviderError::Rejected)?;
        if notification.method != DEPRECATION_NOTICE
            || !self.initialization_complete
            || self.thread_lifecycle_operation != Some(ThreadLifecycleOperation::Resume)
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                    | ThreadLifecyclePhase::AwaitingResponse
            )
            || self.pending.len() != 1
            || !self
                .pending
                .values()
                .any(|method| *method == ClientMethod::ThreadResume)
            || self.active_thread_id.is_none()
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || params.summary.trim().is_empty()
            || params.summary.chars().any(char::is_control)
            || details
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
            || message_bytes > MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
            || self.runtime_warning_count >= MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW
            || next_bytes > MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW
        {
            return Err(ProviderError::Rejected);
        }
        self.runtime_warning_count += 1;
        self.runtime_warning_bytes = next_bytes;
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    }

    fn accept_runtime_warning(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params: RuntimeWarningParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        let active_thread_id = self.active_thread_id.as_deref();
        let message_bytes = params.message.len();
        let next_bytes = self
            .runtime_warning_bytes
            .checked_add(message_bytes)
            .ok_or(ProviderError::Rejected)?;
        let pending_resume_response = self
            .pending
            .values()
            .any(|method| *method == ClientMethod::ThreadResume);
        let resume_correlated = self.thread_lifecycle_operation
            == Some(ThreadLifecycleOperation::Resume)
            && active_thread_id.is_some()
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                | ThreadLifecyclePhase::AwaitingResponse => {
                    pending_resume_response && self.pending.len() == 1
                }
                ThreadLifecyclePhase::AwaitingStarted => self.pending.is_empty(),
                ThreadLifecyclePhase::Complete => {
                    self.retained_usage_snapshot_observed && self.pending.is_empty()
                }
                ThreadLifecyclePhase::Ready | ThreadLifecyclePhase::Deleted => false,
            };
        // A schema-defined warning may precede the first thread/start response.
        // A thread target preceding the first binding is staged against the sole
        // outstanding start RPC. The response and started notification must
        // subsequently bind that exact ID; the warning grants no active thread.
        let start_correlated = self.thread_lifecycle_operation
            == Some(ThreadLifecycleOperation::Start)
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                | ThreadLifecyclePhase::AwaitingResponse => {
                    self.pending.len() == 1
                        && self
                            .pending
                            .values()
                            .any(|method| *method == ClientMethod::ThreadStart)
                }
                ThreadLifecyclePhase::AwaitingStarted => self.pending.is_empty(),
                ThreadLifecyclePhase::Ready
                | ThreadLifecyclePhase::Complete
                | ThreadLifecyclePhase::Deleted => false,
            };
        let turn_correlated = active_thread_id.is_some()
            && self.thread_lifecycle_phase == ThreadLifecyclePhase::Complete
            && self.pending_turn_thread_id.as_deref() == active_thread_id
            && (self
                .pending
                .values()
                .any(|method| *method == ClientMethod::TurnStart)
                || self.turn_response_observed
                || self.turn_started_observed);
        if notification.method != RUNTIME_WARNING
            || !self.initialization_complete
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || (!start_correlated && !resume_correlated && !turn_correlated)
            || params.thread_id.as_deref().is_some_and(|thread_id| {
                !valid_reference(thread_id)
                    || match active_thread_id {
                        Some(expected) => thread_id != expected,
                        None => {
                            !start_correlated
                                || self
                                    .pending_start_warning_thread_id
                                    .as_deref()
                                    .is_some_and(|expected| thread_id != expected)
                        }
                    }
            })
            || params.message.trim().is_empty()
            || message_bytes > MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
            || params.message.chars().any(char::is_control)
            || self.runtime_warning_count >= MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW
            || next_bytes > MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW
        {
            return Err(ProviderError::Rejected);
        }
        if start_correlated && active_thread_id.is_none() && params.thread_id.is_some() {
            self.pending_start_warning_thread_id = params.thread_id;
        }
        self.runtime_warning_count += 1;
        self.runtime_warning_bytes = next_bytes;
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    }

    fn accept_notification_binding(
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

    fn validate_active_turn(&self, thread_id: &str, turn_id: &str) -> Result<(), ProviderError> {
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
