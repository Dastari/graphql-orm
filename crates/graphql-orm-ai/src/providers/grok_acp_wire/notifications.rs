//! Inbound Grok ACP notification and native retry-status normalization.

use std::collections::BTreeSet;

use serde_json::Value;

use super::process::{AiGrokAcpWireProcess, FIXED_TITLE, classified, classify_protocol, rejected};
use crate::{AiProviderFailureCategory as Failure, ProviderError};

// Display notifications are not application execution authority. Grok registers
// unknown model-authored names before reporting their parse/lookup failure.
#[derive(Default)]
pub(super) struct ToolNotifications {
    seen: BTreeSet<String>,
    unidentified: BTreeSet<String>,
    pub(super) awaiting_rejection: BTreeSet<String>,
}

impl AiGrokAcpWireProcess {
    // Native retries stay inside the already admitted prompt. This consumes
    // status only: it never sends another prompt or repeats a broker callback.
    // Provider text is deliberately neither surfaced nor logged.
    pub(super) fn retry_notification(
        value: &Value,
        session: &str,
        notifications: &mut u32,
        maximum: u32,
    ) -> Result<(), ProviderError> {
        if value.get("id").is_some() || value["params"]["sessionId"] != session {
            return Err(rejected());
        }
        let update = &value["params"]["update"];
        match update["type"].as_str() {
            Some("retrying") => {
                let attempt = update["attempt"].as_u64().ok_or_else(rejected)?;
                let limit = update["max_retries"].as_u64().ok_or_else(rejected)?;
                if attempt == 0
                    || attempt > limit
                    || limit > u64::from(maximum)
                    || !update["reason"].is_string()
                    || update.get("error_type").is_some_and(|kind| {
                        !kind.is_null() && kind.as_str().is_none_or(|kind| kind.len() > 80)
                    })
                    || *notifications >= maximum
                {
                    return Err(rejected());
                }
                *notifications += 1;
                Ok(())
            }
            Some("exhausted") => {
                if update["attempts"].as_u64().is_none()
                    || !update["reason"].is_string()
                    || update
                        .get("is_rate_limited")
                        .is_some_and(|flag| !flag.is_boolean())
                {
                    return Err(rejected());
                }
                if update["is_rate_limited"] == true {
                    Err(ProviderError::RateLimited)
                } else {
                    Err(ProviderError::Unavailable)
                }
            }
            Some("failed") => {
                if !update["error_type"].is_string() || !update["message"].is_string() {
                    return Err(rejected());
                }
                Err(ProviderError::Rejected)
            }
            _ => Err(rejected()),
        }
    }

    pub(super) fn notification(
        value: &Value,
        session: Option<&str>,
        history: bool,
        tool_ids: &mut ToolNotifications,
    ) -> Result<Option<String>, ProviderError> {
        let method = value["method"].as_str().ok_or_else(rejected)?;
        if value.get("id").is_some() {
            return Err(rejected());
        }
        if let (Some(expected), Some(actual)) = (session, value["params"]["sessionId"].as_str())
            && expected != actual
        {
            return Err(classified(Failure::ProtocolSessionMismatch));
        }
        if matches!(method, "session/update" | "_x.ai/session_notification")
            && session.is_some()
            && value["params"]["sessionId"].as_str() != session
        {
            return Err(classified(Failure::ProtocolSessionMismatch));
        }
        match method {
            "session/update" => {
                let update = &value["params"]["update"];
                match update["sessionUpdate"].as_str() {
                    Some("agent_message_chunk") => {
                        if history {
                            return Ok(None);
                        }
                        if update["content"]["type"] != "text" {
                            return Err(rejected());
                        }
                        Ok(Some(
                            update["content"]["text"]
                                .as_str()
                                .ok_or_else(rejected)?
                                .into(),
                        ))
                    }
                    Some(
                        "agent_thought_chunk"
                        | "available_commands_update"
                        | "session_info_update"
                        | "current_mode_update",
                    ) => Ok(None),
                    Some("config_option_update") if history => Ok(None),
                    Some("tool_call") => {
                        if history {
                            return Ok(None);
                        }
                        let identity = &update["_meta"]["x.ai/tool"];
                        let unidentified = identity.is_null()
                            && update["kind"] == "other"
                            && update["status"] == "pending";
                        if !unidentified
                            && (!matches!(
                                identity["name"].as_str(),
                                Some("search_tool" | "use_tool")
                            ) || identity["namespace"] != "grok_build")
                        {
                            return Err(classified(Failure::ProtocolNativeTool));
                        }
                        let id = Self::session_id(&update["toolCallId"])
                            .map_err(|e| classify_protocol(e, Failure::ProtocolToolLifecycle))?;
                        if tool_ids.seen.len() >= 8192 || !tool_ids.seen.insert(id.clone()) {
                            return Err(classified(Failure::ProtocolToolLifecycle));
                        }
                        if unidentified {
                            tool_ids.unidentified.insert(id.clone());
                            tool_ids.awaiting_rejection.insert(id);
                        }
                        Ok(None)
                    }
                    Some("tool_call_update") => {
                        if !history {
                            let id = update["toolCallId"].as_str().ok_or_else(rejected)?;
                            if !tool_ids.seen.contains(id) {
                                return Err(classified(Failure::ProtocolToolLifecycle));
                            }
                            if tool_ids.unidentified.contains(id) {
                                // A name missing from Grok's frozen toolset may only
                                // fail before execution; success/progress stays closed.
                                if update["status"] != "failed"
                                    || !tool_ids.awaiting_rejection.remove(id)
                                {
                                    return Err(classified(Failure::ProtocolNativeTool));
                                }
                            }
                        }
                        Ok(None)
                    }
                    _ => Err(classified(Failure::ProtocolUnknownNotification)),
                }
            }
            "_x.ai/session_notification" => {
                match value["params"]["update"]["sessionUpdate"].as_str() {
                    Some("session_summary_generated") => {
                        if value["params"]["_meta"]["x.ai/titleIsManual"] != true
                            || value["params"]["update"]["session_summary"] != FIXED_TITLE
                        {
                            return Err(classified(Failure::ProtocolSideInference));
                        }
                        Ok(None)
                    }
                    Some("background_tasks") => {
                        let update = &value["params"]["update"];
                        if !update["tasks"].as_array().is_some_and(Vec::is_empty)
                            || update["truncated"] == true
                        {
                            return Err(classified(Failure::ProtocolBackgroundActivity));
                        }
                        Ok(None)
                    }
                    Some(
                        "usage"
                        | "model_changed"
                        | "response_completed"
                        | "turn_completed"
                        | "pending_interaction"
                        | "interaction_resolved"
                        | "prompt_complete"
                        | "session_title"
                        | "session_title_updated"
                        | "token_usage"
                        | "tool_call_delta_chunk",
                    ) => Ok(None),
                    // Compaction, unaccounted side inference and unknown
                    // execution events cannot quietly extend a bounded prompt.
                    Some("compaction_started" | "compaction_completed") => {
                        Err(classified(Failure::ProtocolSideInference))
                    }
                    _ => Err(classified(Failure::ProtocolUnknownNotification)),
                }
            }
            "_x.ai/mcp/servers_updated"
            | "_x.ai/session/setup"
            | "_x.ai/mcp/init_progress"
            | "_x.ai/mcp_initialized"
            | "_x.ai/sessions/changed"
            | "_x.ai/queue/changed"
            | "_x.ai/mcp/server_status"
            | "_x.ai/models/update"
            | "_x.ai/settings/update"
            | "_x.ai/announcements/update"
            | "_x.ai/session/prompt_complete" => Ok(None),
            _ => Err(classified(Failure::ProtocolUnknownNotification)),
        }
    }
}
