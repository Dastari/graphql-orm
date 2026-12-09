use base64::Engine as _;
use serde_json::json;

use super::super::constants::MAXIMUM_TEXT_BYTES;
use super::super::protocol_wire::{
    ClientMethod, closed_thread_config, developer_instructions_with_web_search_limit,
};
use super::super::schema_projection::project_codex_dynamic_tools;
use super::super::turn_input::AiCodexAppServerTurnInput;
use super::AiCodexAppServerProtocolActor;
use crate::ProviderError;
use crate::provider::ModelToolOffer;

impl AiCodexAppServerProtocolActor {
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
}
