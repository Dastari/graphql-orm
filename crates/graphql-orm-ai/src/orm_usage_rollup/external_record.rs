use super::validation::{checked_five_channel_sum, to_non_negative_i64};
use crate::harness_text::is_control_or_format;
use crate::persistence::AiExternalUsageEntryRecord;
use crate::{
    AiError, AiExternalUsageRecordInput, AiHarnessDriverKind, AiHarnessInstanceId, AiScope,
    MAX_AI_EXTERNAL_SESSION_ID_BYTES, MAX_AI_USAGE_DEDUPE_KEY_BYTES,
    MAX_AI_USAGE_TIMESTAMP_SECONDS,
};

const MAXIMUM_MODEL_LENGTH: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ValidatedExternalRecord {
    pub(super) dedupe_key: String,
    pub(super) harness_kind: AiHarnessDriverKind,
    pub(super) provider_instance_id: AiHarnessInstanceId,
    pub(super) provider_kind: String,
    pub(super) external_session_id: String,
    pub(super) provider_model: String,
    pub(super) recorded_at: i64,
    pub(super) uncached_input_tokens: i64,
    pub(super) cached_input_tokens: i64,
    pub(super) cache_write_input_tokens: i64,
    pub(super) output_tokens: i64,
    pub(super) reasoning_output_tokens: i64,
    pub(super) cost_microunits: Option<i64>,
    pub(super) cache_savings_microunits: Option<i64>,
}

impl ValidatedExternalRecord {
    pub(super) fn from_input(input: AiExternalUsageRecordInput) -> Result<Self, AiError> {
        if input.dedupe_key.is_empty()
            || input.dedupe_key.trim() != input.dedupe_key
            || input.dedupe_key.len() > MAX_AI_USAGE_DEDUPE_KEY_BYTES
            || !input.dedupe_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(AiError::InvalidInput(
                "invalid external usage dedupe_key".to_owned(),
            ));
        }
        let external_session_id = input.external_session_id.trim().to_owned();
        if external_session_id.is_empty()
            || external_session_id.len() > MAX_AI_EXTERNAL_SESSION_ID_BYTES
            || external_session_id.chars().any(is_control_or_format)
        {
            return Err(AiError::InvalidInput(
                "invalid external usage session id".to_owned(),
            ));
        }
        let provider_model = input.provider_model.trim().to_owned();
        if provider_model.is_empty()
            || provider_model.len() > MAXIMUM_MODEL_LENGTH
            || provider_model.chars().any(is_control_or_format)
        {
            return Err(AiError::InvalidInput(
                "invalid external usage provider model".to_owned(),
            ));
        }
        if !(0..=MAX_AI_USAGE_TIMESTAMP_SECONDS).contains(&input.recorded_at) {
            return Err(AiError::InvalidInput(
                "invalid external usage recorded_at timestamp".to_owned(),
            ));
        }
        let uncached_input_tokens = to_non_negative_i64(input.uncached_input_tokens)?;
        let cached_input_tokens = to_non_negative_i64(input.cached_input_tokens)?;
        let cache_write_input_tokens = to_non_negative_i64(input.cache_write_input_tokens)?;
        let output_tokens = to_non_negative_i64(input.output_tokens)?;
        let reasoning_output_tokens = to_non_negative_i64(input.reasoning_output_tokens)?;
        let _total = checked_five_channel_sum(
            uncached_input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
        )
        .map_err(|_| AiError::InvalidInput("external usage token sum overflow".to_owned()))?;
        let cost_microunits = input.cost_microunits.map(to_non_negative_i64).transpose()?;
        let cache_savings_microunits = input
            .cache_savings_microunits
            .map(to_non_negative_i64)
            .transpose()?;

        Ok(Self {
            dedupe_key: input.dedupe_key,
            harness_kind: input.harness_kind,
            provider_instance_id: input.provider_instance_id,
            provider_kind: input.provider_kind.as_str().to_owned(),
            external_session_id,
            provider_model,
            recorded_at: input.recorded_at,
            uncached_input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
            cost_microunits,
            cache_savings_microunits,
        })
    }

    pub(super) fn matches_persisted(
        &self,
        existing: &AiExternalUsageEntryRecord,
        scope: &AiScope,
        principal_kind: &str,
        principal_subject: &str,
    ) -> bool {
        existing.scope_kind == scope.kind
            && existing.scope_id == scope.id
            && existing.tenant_id == scope.tenant_id
            && existing.principal_kind == principal_kind
            && existing.principal_subject == principal_subject
            && existing.external_session_id == self.external_session_id
            && existing.provider_kind == self.provider_kind
            && existing.harness_kind == self.harness_kind.as_str()
            && existing.provider_instance_id == self.provider_instance_id.as_str()
            && existing.provider_model == self.provider_model
            && existing.uncached_input_tokens == self.uncached_input_tokens
            && existing.cached_input_tokens == self.cached_input_tokens
            && existing.cache_write_input_tokens == self.cache_write_input_tokens
            && existing.output_tokens == self.output_tokens
            && existing.reasoning_output_tokens == self.reasoning_output_tokens
            && existing.cost_microunits == self.cost_microunits
            && existing.cache_savings_microunits == self.cache_savings_microunits
            && existing.recorded_at == self.recorded_at
    }
}
