use serde_json::Value;

use crate::ProviderError;

use super::protocol::rejected;

/// Complete prompt-level token usage decoded from Grok ACP `_meta.usage`.
/// This reports provider counters, not billing authority or budget settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiGrokAcpUsage {
    /// Full input including cache reads and creation; do not add cache twice.
    pub input_tokens: u64,
    /// Provider-reported output including reasoning.
    pub output_tokens: u64,
    /// Cache-read subset of input.
    pub cached_input_tokens: u64,
    /// Main-agent model rounds in this prompt.
    pub model_calls: u64,
}

/// Protocol/storage sanity bound, deliberately independent of request estimates.
pub(in crate::providers) const MAX_USAGE_TOKENS: u64 = 1_000_000_000_000;

impl AiGrokAcpUsage {
    /// Decodes exact prompt usage, rejecting missing/incomplete counters,
    /// model drift, inconsistent sums and protocol token/round sanity overruns.
    /// Token bounds are protocol validation bounds, never reservation estimates.
    /// The caller must pass the nested `usage`, never last-call `_meta` fields.
    ///
    /// # Errors
    /// Returns a content-free protocol error. No missing counter becomes zero.
    pub fn decode(
        usage: &Value,
        model: &str,
        maximum_input_tokens: u64,
        maximum_output_tokens: u64,
        maximum_model_calls: u64,
    ) -> Result<Self, ProviderError> {
        fn counter(value: &Value, key: &str) -> Result<u64, ProviderError> {
            value[key].as_u64().ok_or_else(rejected)
        }
        if !usage.is_object()
            || usage
                .get("usageIsIncomplete")
                .is_some_and(|v| v != &Value::Bool(false))
        {
            return Err(ProviderError::Classified(
                crate::AiProviderFailureCategory::UsageIncomplete,
            ));
        }
        let rejected = || ProviderError::Classified(crate::AiProviderFailureCategory::UsageInvalid);
        let counter = |value: &Value, key: &str| counter(value, key).map_err(|_| rejected());
        let input_tokens = counter(usage, "inputTokens")?;
        let output_tokens = counter(usage, "outputTokens")?;
        let cached_input_tokens = counter(usage, "cachedReadTokens")?;
        let creation = counter(usage, "cacheCreationTokens")?;
        let reasoning = counter(usage, "reasoningTokens")?;
        let model_calls = counter(usage, "modelCalls")?;
        if model_calls > maximum_model_calls {
            return Err(ProviderError::Classified(
                crate::AiProviderFailureCategory::ExecutionLimit,
            ));
        }
        let models = usage["modelUsage"].as_object().ok_or_else(rejected)?;
        let row = models.get(model).ok_or_else(rejected)?;
        if models.len() != 1
            || input_tokens > maximum_input_tokens
            || output_tokens > maximum_output_tokens
            || model_calls == 0
            || model_calls > maximum_model_calls
            || counter(usage, "numTurns")? != model_calls
            || cached_input_tokens
                .checked_add(creation)
                .is_none_or(|n| n > input_tokens)
            || reasoning > output_tokens
            || input_tokens.checked_add(output_tokens) != Some(counter(usage, "totalTokens")?)
        {
            return Err(rejected());
        }
        for key in [
            "inputTokens",
            "outputTokens",
            "cachedReadTokens",
            "cacheCreationTokens",
            "reasoningTokens",
            "totalTokens",
            "modelCalls",
        ] {
            if counter(row, key)? != counter(usage, key)? {
                return Err(rejected());
            }
        }
        Ok(Self {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            model_calls,
        })
    }
}
