use serde::Deserialize;

use super::OpenAiWebhookEventKind;
use crate::AiError;

const MAXIMUM_PROVIDER_REFERENCE_BYTES: usize = 200;

#[derive(Deserialize)]
struct WireWebhookEvent {
    id: String,
    #[serde(rename = "type")]
    event_type: String,
    created_at: i64,
    data: Option<WireWebhookData>,
}

#[derive(Deserialize)]
struct WireWebhookData {
    id: Option<String>,
}

pub(super) struct ParsedWebhookEnvelope {
    pub(super) provider_event_id: String,
    pub(super) event_kind: OpenAiWebhookEventKind,
    pub(super) provider_response_id: Option<String>,
    pub(super) provider_created_at: i64,
}

pub(super) fn parse_verified_envelope(
    body: &str,
    received_at: i64,
    tolerance: i64,
) -> Result<ParsedWebhookEnvelope, AiError> {
    let payload: WireWebhookEvent = serde_json::from_str(body)
        .map_err(|_| AiError::InvalidInput("invalid OpenAI webhook body".to_owned()))?;
    if !valid_provider_id(&payload.id, "evt_")
        || payload.created_at <= 0
        || payload.created_at > received_at.saturating_add(tolerance)
    {
        return Err(AiError::InvalidInput(
            "invalid OpenAI webhook body".to_owned(),
        ));
    }
    let event_kind = match payload.event_type.as_str() {
        "response.completed" => OpenAiWebhookEventKind::ResponseCompleted,
        "response.failed" => OpenAiWebhookEventKind::ResponseFailed,
        "response.incomplete" => OpenAiWebhookEventKind::ResponseIncomplete,
        "response.cancelled" => OpenAiWebhookEventKind::ResponseCancelled,
        _ => OpenAiWebhookEventKind::Unsupported,
    };
    let provider_response_id = if event_kind.is_terminal_response() {
        let response_id = payload
            .data
            .and_then(|data| data.id)
            .filter(|value| valid_provider_id(value, "resp_"))
            .ok_or_else(|| AiError::InvalidInput("invalid OpenAI webhook body".to_owned()))?;
        Some(response_id)
    } else {
        None
    };
    Ok(ParsedWebhookEnvelope {
        provider_event_id: payload.id,
        event_kind,
        provider_response_id,
        provider_created_at: payload.created_at,
    })
}

fn valid_provider_id(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix)
        && (prefix.len() + 1..=MAXIMUM_PROVIDER_REFERENCE_BYTES).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
