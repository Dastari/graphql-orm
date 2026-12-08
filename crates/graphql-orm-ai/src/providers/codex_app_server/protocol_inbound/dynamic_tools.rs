use serde_json::Value;

use super::super::constants::valid_reference;
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::super::protocol_wire::AiCodexAppServerInbound;
use crate::{ProviderDynamicToolCall, ProviderError};

impl AiCodexAppServerProtocolActor {
    pub(super) fn accept_dynamic_tool_call_request(
        &mut self,
        object: &serde_json::Map<String, Value>,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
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
        Ok(inbound)
    }

    pub(super) fn accept_dynamic_tool_lifecycle(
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
}
