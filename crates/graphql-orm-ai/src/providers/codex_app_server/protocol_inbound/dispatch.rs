use serde_json::Value;

use super::super::constants::{
    DEPRECATION_NOTICE, REMOTE_CONTROL_STATUS_CHANGED, RUNTIME_WARNING, THREAD_TOKEN_USAGE_UPDATED,
};
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::super::protocol_wire::{
    AiCodexAppServerInbound, CodexAppServerNotificationEnvelope, allowed_notification,
    project_thread_echoes, project_turn_echoes, project_user_message,
    validate_allowed_notification,
};
use crate::ProviderError;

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
            return self.accept_dynamic_tool_call_request(object);
        }
        if let Some(id) = object.get("id").and_then(Value::as_u64) {
            return self.accept_response_frame(id, object);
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
            self.finish_completed_turn(&params)?;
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
}
