use serde::Deserialize;

use crate::{AiError, AiProviderCallResult, ProviderEvent};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProviderUiIntentEnvelope {
    pub(super) format_version: u32,
    pub(super) intent_type: String,
    pub(super) payload: serde_json::Value,
}

pub(super) fn extract_envelope(
    result: &AiProviderCallResult,
    maximum_bytes: usize,
) -> Result<ProviderUiIntentEnvelope, AiError> {
    let mut text = String::new();
    let mut started = false;
    let mut usage_seen = false;
    let mut completed = false;
    for event in result.events() {
        match event {
            ProviderEvent::ResponseStarted { response_id } => {
                if started || usage_seen || completed || !text.is_empty() {
                    return Err(AiError::InvalidInput(
                        "UI intent provider event sequence is invalid".to_owned(),
                    ));
                }
                validate_response_id(response_id.as_deref(), result.provider_response_id())?;
                started = true;
            }
            ProviderEvent::TextDelta { text: delta } => {
                if !started || usage_seen || completed {
                    return Err(AiError::InvalidInput(
                        "UI intent provider event sequence is invalid".to_owned(),
                    ));
                }
                if text
                    .len()
                    .checked_add(delta.len())
                    .is_none_or(|size| size > maximum_bytes)
                {
                    return Err(AiError::InvalidInput(
                        "UI intent envelope exceeds delivery limits".to_owned(),
                    ));
                }
                text.push_str(delta);
            }
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
            } => {
                if !started
                    || usage_seen
                    || completed
                    || *input_tokens != result.usage().input_tokens
                    || *output_tokens != result.usage().output_tokens
                    || *cached_input_tokens != result.cached_input_tokens()
                {
                    return Err(AiError::InvalidInput(
                        "UI intent provider usage evidence is invalid".to_owned(),
                    ));
                }
                usage_seen = true;
            }
            ProviderEvent::ResponseCompleted { response_id } => {
                if !started || !usage_seen || completed {
                    return Err(AiError::InvalidInput(
                        "UI intent provider event sequence is invalid".to_owned(),
                    ));
                }
                validate_response_id(response_id.as_deref(), result.provider_response_id())?;
                completed = true;
            }
            ProviderEvent::ReasoningSummaryDelta { .. }
            | ProviderEvent::ToolCallStarted { .. }
            | ProviderEvent::ToolArgumentsDelta { .. }
            | ProviderEvent::ToolCallCompleted { .. }
            | ProviderEvent::BuiltinToolStarted { .. }
            | ProviderEvent::BuiltinToolCompleted { .. }
            | ProviderEvent::Citation { .. }
            | ProviderEvent::Unknown { .. } => {
                return Err(AiError::InvalidInput(
                    "UI intent provider output is not a strict envelope".to_owned(),
                ));
            }
        }
    }
    if text.is_empty() || !started || !usage_seen || !completed {
        return Err(AiError::InvalidInput(
            "UI intent provider output is incomplete".to_owned(),
        ));
    }
    serde_json::from_str(&text)
        .map_err(|_| AiError::InvalidInput("invalid UI intent provider envelope".to_owned()))
}

fn validate_response_id(observed: Option<&str>, expected: Option<&str>) -> Result<(), AiError> {
    if observed.is_some_and(|observed| Some(observed) != expected) {
        return Err(AiError::Conflict);
    }
    Ok(())
}
