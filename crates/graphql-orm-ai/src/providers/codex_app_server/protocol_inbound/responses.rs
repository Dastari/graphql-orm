use serde_json::Value;

use super::super::constants::{
    MAXIMUM_THREAD_STATE_INDEX_RECORDS, THREAD_STATE_INDEX_PAGE_SIZE, valid_reference,
};
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::super::protocol_wire::{
    AiCodexAppServerInbound, ClientMethod, ThreadLifecycleOperation, ThreadLifecyclePhase,
    client_method_name, nested_reference, opaque_reference_fingerprint, project_thread_echoes,
    project_turn_echoes, validate_optional_reference,
};
use crate::ProviderError;

impl AiCodexAppServerProtocolActor {
    pub(super) fn accept_response_frame(
        &mut self,
        id: u64,
        object: &serde_json::Map<String, Value>,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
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
        Ok(AiCodexAppServerInbound::Response {
            id,
            method: client_method_name(method),
            result,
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
}
