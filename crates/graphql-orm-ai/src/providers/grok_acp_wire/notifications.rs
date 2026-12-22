//! Inbound Grok ACP notification and native retry-status normalization.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::process::{AiGrokAcpWireProcess, FIXED_TITLE, classified, classify_protocol, rejected};
use crate::providers::acp::{exact_session_update, has_exact_keys};
use crate::providers::harness_tolerance::{
    MAXIMUM_UNKNOWN_NOTIFICATIONS, tolerates_unknown_fields, tolerates_unknown_notification,
};
use crate::{AiProviderFailureCategory as Failure, ProviderError};

// Display notifications are not application execution authority. Grok registers
// unknown model-authored names before reporting their parse/lookup failure.
#[derive(Default)]
pub(super) struct ToolNotifications {
    seen: BTreeSet<String>,
    unidentified: BTreeSet<String>,
    unknown_notifications: u16,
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

    /// Checks a report of the session's settings that arrives during a
    /// prompt. `None` means that the message is not such a report.
    ///
    /// The settings were fixed before the prompt, so a report may only repeat
    /// them, in exactly the shape that Grok gives it. Grok reports a mode only
    /// when it enters or leaves plan mode, which this adapter never asks for.
    pub(super) fn settings_report(
        value: &Value,
        session: &str,
        model: &str,
        effort: &str,
    ) -> Option<Result<(), ProviderError>> {
        let kind = value["params"]["update"]["sessionUpdate"].as_str()?;
        let update = &value["params"]["update"];
        let (repeats_settings, is_exact) = match (value["method"].as_str()?, kind) {
            ("session/update", "current_mode_update") => (true, false),
            ("session/update", "config_option_update") => (
                Self::option_matches(update, "model", model)
                    && Self::option_matches(update, "reasoning_effort", effort),
                exact_session_update(value, session, &["sessionUpdate", "configOptions"])
                    .and_then(|update| update["configOptions"].as_array())
                    .is_some_and(|options| {
                        options.len() == 2
                            && options.iter().all(|option| {
                                is_exact_option(option, "model", "model")
                                    || is_exact_option(option, "reasoning_effort", "thought_level")
                            })
                    }),
            ),
            ("_x.ai/session_notification", "model_changed") => (
                update["model_id"] == model && update["reasoning_effort"] == effort,
                exact_session_update(
                    value,
                    session,
                    &["sessionUpdate", "model_id", "reasoning_effort"],
                )
                .is_some(),
            ),
            _ => return None,
        };
        Some(if value["params"]["sessionId"] != session {
            Err(classified(Failure::ProtocolSessionMismatch))
        } else if !repeats_settings {
            Err(classified(Failure::ProtocolModelMismatch))
        } else if !is_exact {
            Err(rejected())
        } else {
            Ok(())
        })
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
                        "agent_thought_chunk" | "available_commands_update" | "session_info_update",
                    ) => Ok(None),
                    // During a prompt `settings_report` decides these.
                    Some("config_option_update" | "current_mode_update") if history => Ok(None),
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
                    kind => Self::ignore_unknown_update(value, kind, session, tool_ids),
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
                    Some("model_changed") if history => Ok(None),
                    Some(
                        "usage"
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
                    // Known status updates with their own place in the turn.
                    Some("retry_state") => Err(classified(Failure::ProtocolUnknownNotification)),
                    kind => Self::ignore_unknown_update(value, kind, session, tool_ids),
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
            // The session field was compared above only when the caller
            // knows its session.
            _ => Self::ignore_unknown(
                value,
                method,
                value["params"].as_object(),
                if session.is_some() {
                    &["sessionId"]
                } else {
                    &[]
                },
                tool_ids,
            ),
        }
    }

    /// Drops an unknown session update when its kind and fields are
    /// informational. `session` is the session that the caller compared the
    /// envelope with; without one, a `sessionId` in the envelope is refused.
    fn ignore_unknown_update(
        value: &Value,
        kind: Option<&str>,
        session: Option<&str>,
        notifications: &mut ToolNotifications,
    ) -> Result<Option<String>, ProviderError> {
        let known: &[&str] = if session.is_some() {
            &["sessionId", "update"]
        } else {
            &["update"]
        };
        let envelope_is_informational = value["params"]
            .as_object()
            .is_some_and(|params| tolerates_unknown_fields(params, known));
        match kind {
            Some(kind) if envelope_is_informational => Self::ignore_unknown(
                value,
                kind,
                value["params"]["update"].as_object(),
                &[],
                notifications,
            ),
            _ => Err(classified(Failure::ProtocolUnknownNotification)),
        }
    }

    /// The caller has refused a message with an `id` and one whose envelope
    /// names another session. `checked` is that envelope's session field, when
    /// `payload` is the envelope.
    fn ignore_unknown(
        value: &Value,
        name: &str,
        payload: Option<&Map<String, Value>>,
        checked: &[&str],
        notifications: &mut ToolNotifications,
    ) -> Result<Option<String>, ProviderError> {
        let envelope_is_informational = value.as_object().is_some_and(|envelope| {
            !envelope.contains_key("result")
                && !envelope.contains_key("error")
                && tolerates_unknown_fields(envelope, &["jsonrpc", "method", "params"])
        });
        let session_is_readable = value["params"]
            .get("sessionId")
            .is_none_or(Value::is_string);
        let frame_bytes = serde_json::to_vec(value).map_err(|_| rejected())?.len();
        if !envelope_is_informational
            || !session_is_readable
            || notifications.unknown_notifications >= MAXIMUM_UNKNOWN_NOTIFICATIONS
            || !payload.is_some_and(|payload| {
                tolerates_unknown_notification(name, payload, checked, frame_bytes)
            })
        {
            return Err(classified(Failure::ProtocolUnknownNotification));
        }
        notifications.unknown_notifications += 1;
        tracing::debug!("dropped an unknown informational Grok notification");
        Ok(None)
    }
}

/// Whether `option` is a selector in the shape Grok builds for its model and
/// effort. The offered choices are catalogue data, so only their shape is
/// checked.
fn is_exact_option(option: &Value, id: &str, category: &str) -> bool {
    option.as_object().is_some_and(|fields| {
        has_exact_keys(
            fields,
            &["id", "name", "category", "type", "currentValue", "options"],
        ) && fields["id"] == id
            && fields["name"].is_string()
            && fields["category"] == category
            && fields["type"] == "select"
            && fields["options"]
                .as_array()
                .is_some_and(|choices| choices.iter().all(is_exact_choice))
    })
}

fn is_exact_choice(choice: &Value) -> bool {
    choice.as_object().is_some_and(|fields| {
        (has_exact_keys(fields, &["value", "name"])
            || has_exact_keys(fields, &["value", "name", "description"]))
            && fields.values().all(Value::is_string)
    })
}
