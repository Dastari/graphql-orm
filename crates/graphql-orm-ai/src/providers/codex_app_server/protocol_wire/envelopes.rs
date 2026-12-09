use serde::Deserialize;
use serde_json::Value;

use super::super::constants::valid_reference;
use crate::ProviderError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct CodexAppServerNotificationEnvelope {
    pub(in super::super) method: String,
    pub(in super::super) params: Value,
    #[serde(default, rename = "emittedAtMs")]
    pub(in super::super) emitted_at_ms: OptionalNotificationTimestamp,
}

impl CodexAppServerNotificationEnvelope {
    pub(in super::super) fn validate(&self) -> Result<(), ProviderError> {
        if self
            .emitted_at_ms
            .0
            .is_some_and(|emitted_at_ms| emitted_at_ms <= 0)
            || !self.params.is_object()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ReadStateChangedEnvelope {
    #[serde(rename = "method")]
    pub(in super::super) _method: String,
    pub(in super::super) params: ReadStateChangedParams,
    #[serde(default, rename = "emittedAtMs")]
    pub(in super::super) _emitted_at_ms: OptionalNotificationTimestamp,
}

// Closed projection of the identical 0.165.0/0.166.0 read-marker schemas.
// References are display metadata, never lifecycle or execution evidence.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct ReadStateChangedParams {
    pub(in super::super) thread_id: String,
    pub(in super::super) read_state: ReadState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct ReadState {
    pub(in super::super) revision: String,
    pub(in super::super) first_unread: Option<UnreadPosition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "camelCase")]
pub(in super::super) enum UnreadPosition {
    ThreadStart {},
    Turn {
        #[serde(rename = "turnId")]
        turn_id: String,
    },
}

#[derive(Default)]
pub(in super::super) struct OptionalNotificationTimestamp(pub(in super::super) Option<i64>);

impl<'de> Deserialize<'de> for OptionalNotificationTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        i64::deserialize(deserializer).map(|value| Self(Some(value)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct DisabledRemoteControlStatusParams {
    #[serde(rename = "status")]
    pub(in super::super) _status: DisabledRemoteControlStatus,
    pub(in super::super) server_name: String,
    pub(in super::super) installation_id: String,
    #[serde(rename = "environmentId")]
    pub(in super::super) _environment_id: (),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DeprecationNoticeParams {
    pub(in super::super) summary: String,
    pub(in super::super) details: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct RuntimeWarningParams {
    pub(in super::super) thread_id: Option<String>,
    pub(in super::super) message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct ThreadTokenUsageUpdatedParams {
    pub(in super::super) thread_id: String,
    pub(in super::super) turn_id: String,
    pub(in super::super) token_usage: ThreadTokenUsage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct ThreadTokenUsage {
    pub(in super::super) last: TokenUsageBreakdown,
    pub(in super::super) total: TokenUsageBreakdown,
    pub(in super::super) model_context_window: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in super::super) struct TokenUsageBreakdown {
    pub(in super::super) input_tokens: i64,
    pub(in super::super) cached_input_tokens: i64,
    #[serde(default)]
    pub(in super::super) cache_write_input_tokens: i64,
    pub(in super::super) output_tokens: i64,
    pub(in super::super) reasoning_output_tokens: i64,
    pub(in super::super) total_tokens: i64,
}

impl TokenUsageBreakdown {
    pub(in super::super) fn validate(&self) -> Result<(), ProviderError> {
        if [
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
        .into_iter()
        .any(|value| value < 0)
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

pub(in super::super) fn validate_thread_token_usage(
    params: &Value,
) -> Result<ThreadTokenUsageUpdatedParams, ProviderError> {
    let usage: ThreadTokenUsageUpdatedParams =
        serde_json::from_value(params.clone()).map_err(|_| ProviderError::Rejected)?;
    usage.token_usage.last.validate()?;
    usage.token_usage.total.validate()?;
    if !valid_reference(&usage.thread_id)
        || !valid_reference(&usage.turn_id)
        || usage
            .token_usage
            .model_context_window
            .is_some_and(|value| value < 0)
        || usage.token_usage.total.total_tokens < usage.token_usage.last.total_tokens
    {
        return Err(ProviderError::Rejected);
    }
    Ok(usage)
}

#[derive(Deserialize)]
pub(in super::super) enum DisabledRemoteControlStatus {
    #[serde(rename = "disabled")]
    Disabled,
}
