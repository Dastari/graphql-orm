//! Outbound turn, interruption and dynamic-tool response frames.

use std::sync::atomic::Ordering;

use base64::Engine as _;
use serde_json::{Value, json};
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;

use super::constants::MAXIMUM_TEXT_BYTES;
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::protocol_types::{ClientMethod, ThreadLifecycleOperation, ThreadLifecyclePhase};
use super::protocol_writer::AiCodexAppServerWriter;
#[cfg(test)]
use super::protocol_writer::BEFORE_CODEX_TURN_WRITE;
use super::schema_projection::project_codex_dynamic_tools;
use super::turn_input::{AiCodexAppServerTurnDispatch, AiCodexAppServerTurnInput};
use super::validation::valid_reference;
use crate::ProviderError;
use crate::provider::ModelToolOffer;

impl AiCodexAppServerProtocolActor {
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

    /// Encodes marker-only text and SDK-verified image input for a lifecycle-complete thread.
    ///
    /// Use [`Self::write_turn`] to deliver a consuming dispatch.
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
        let id = self.next_id;
        let (frame, next_id) = self.prepare_turn(thread_id, input)?;
        self.next_id = next_id;
        self.register_turn(thread_id, input, id);
        Ok(frame)
    }

    fn prepare_turn(
        &self,
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<(Vec<u8>, u64), ProviderError> {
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
        let id = self.next_id;
        let next_id = id.checked_add(1).ok_or(ProviderError::Rejected)?;
        if self.pending.contains_key(&id) {
            return Err(ProviderError::Rejected);
        }
        let params = Self::turn_params(thread_id, input, input.input())?;
        let frame = self.encode(json!({"id": id, "method": "turn/start", "params": params}))?;
        Ok((frame, next_id))
    }

    fn register_turn(&mut self, thread_id: &str, input: &AiCodexAppServerTurnInput, id: u64) {
        let previous = self.pending.insert(id, ClientMethod::TurnStart);
        debug_assert!(previous.is_none());
        self.thread_lifecycle_operation = None;
        self.pending_turn_thread_id = Some(thread_id.to_owned());
        self.readiness_probe_tool_id = input.readiness_probe_tool_id.clone();
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
        self.active_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        self.started_web_search_calls = 0;
    }

    /// Consumes a dispatch and writes one `turn/start` frame.
    ///
    /// The marker frame is checked against this actor's full frame ceiling.
    /// Resolved data is written only once, inside the writer lock and within
    /// the dispatch's freshness bound. Otherwise the marker frame is written.
    /// Both scoped forms check the process and dispatch scope at the writer.
    /// The actor retires the request ID before attempting transport and
    /// registers the pending turn only after the write and flush succeed.
    /// A failed or cancelled transport write poisons the writer, with
    /// synchronous process-tree termination for scoped writes. A kill
    /// requested during a write cannot retract bytes already on the wire.
    /// If the write completes before the guard observes the kill, the frame
    /// is registered in the same poll as the successful flush.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid lifecycle, input or source
    /// authorization, a closed dispatch, frame overflow, or failed transport.
    pub async fn write_turn<W: AsyncWrite + Unpin + Send>(
        &mut self,
        thread_id: &str,
        dispatch: AiCodexAppServerTurnDispatch,
        writer: &AiCodexAppServerWriter<W>,
    ) -> Result<(), ProviderError> {
        let AiCodexAppServerTurnDispatch {
            input,
            resolved,
            scope,
        } = dispatch;
        let mut writer = writer.state.lock().await;
        if writer.poisoned {
            return Err(ProviderError::Rejected);
        }
        input.authorize_tool_source_delivery().await?;
        let scope = match scope {
            Some(mut scope) => {
                let process = scope.process.upgrade().ok_or(ProviderError::Rejected)?;
                if !matches!(
                    scope.ended.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ) || process.kill_requested.load(Ordering::Acquire)
                {
                    return Err(ProviderError::Rejected);
                }
                Some((scope, process))
            }
            None if resolved.is_some() => return Err(ProviderError::Rejected),
            None => None,
        };
        let id = self.next_id;
        let (marker, next_id) = self.prepare_turn(thread_id, &input)?;
        let resolved = resolved.and_then(|resolved| {
            let mut text = input.input().to_vec();
            for (index, replacement) in resolved.replacements {
                text[index] = replacement;
            }
            if !input.text_fits(&text) {
                return None;
            }
            let params = Self::turn_params(thread_id, &input, &text).ok()?;
            let frame = self
                .encode(json!({"id": id, "method": "turn/start", "params": params}))
                .ok()?;
            Some((resolved.deadline, frame))
        });
        #[cfg(test)]
        let _active_at_boundary = BEFORE_CODEX_TURN_WRITE
            .take()
            .and_then(|before_write| before_write());
        self.next_id = next_id;
        if let Some((mut scope, process)) = scope {
            writer
                .write_scoped_turn(&process, &mut scope.ended, &marker, resolved)
                .await?;
        } else {
            writer.write_frame(&marker).await?;
        }
        self.register_turn(thread_id, &input, id);
        Ok(())
    }

    fn turn_params(
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
        text: &[String],
    ) -> Result<Value, ProviderError> {
        let mut params = json!({
            "threadId": thread_id,
            "input": input.protocol_input(text)?,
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
        Ok(params)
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
}
