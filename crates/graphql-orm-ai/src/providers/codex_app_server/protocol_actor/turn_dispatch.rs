use serde_json::{Value, json};
use tokio::io::AsyncWrite;

use super::super::constants::{provider_timeout_error, valid_reference};
use super::super::process::IncompleteCodexDispatch;
use super::super::protocol_wire::{
    ClientMethod, ThreadLifecycleOperation, ThreadLifecyclePhase, write_turn_frame,
};
use super::super::schema_projection::project_codex_dynamic_tools;
use super::super::turn_input::{AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput};
use super::AiCodexAppServerProtocolActor;
use crate::ProviderError;
use crate::entity_references::{ResolvedWrite, write_resolved_before};

impl AiCodexAppServerProtocolActor {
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
}
