use serde_json::Value;

use super::super::constants::{MAXIMUM_TEXT_BLOCKS, THREAD_TOKEN_USAGE_UPDATED, valid_reference};
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::super::protocol_wire::{
    ClientMethod, ThreadLifecycleOperation, ThreadLifecyclePhase, direct_reference,
    nested_reference, validate_thread_token_usage,
};
use crate::ProviderError;

impl AiCodexAppServerProtocolActor {
    pub(super) fn finish_completed_turn(&mut self, params: &Value) -> Result<(), ProviderError> {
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
        Ok(())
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
