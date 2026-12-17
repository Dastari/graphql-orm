//! Authoritative in-band current-turn usage decoder and cumulative deduplicator
//! for Antigravity ACP.
//!
//! Parses only reviewed in-band current-turn counters with checked arithmetic,
//! deduplicates cumulative updates, rejects retrograde counters and unknown
//! token fields, and emits authoritative usage **exactly once** on a clean
//! terminal response. Missing, inconsistent, failed, or cancelled usage stays
//! uncertain (never fabricates zeros and never infers quota).

use serde_json::Value;

use crate::{AiProviderFailureCategory as Failure, ProviderError};

/// Protocol sanity bound on token counters (independent of reservation estimates).
pub(crate) const MAX_ANTIGRAVITY_USAGE_TOKENS: u64 = 1_000_000_000_000;

/// Allowed reviewed fields inside an Antigravity ACP usage payload.
const ALLOWED_USAGE_FIELDS: &[&str] = &[
    "model",
    "inputTokens",
    "outputTokens",
    "cachedReadTokens",
    "cacheCreationTokens",
    "reasoningTokens",
    "totalTokens",
    "modelCalls",
    "usageIsIncomplete",
];

/// Authoritative in-band current-turn token usage decoded from Antigravity ACP.
///
/// Reports provider counters for one completed interactive turn; carries no
/// quota or billing inference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiAntigravityAcpUsage {
    /// Full input tokens including cached read and cache creation subsets.
    pub input_tokens: u64,
    /// Full output tokens including reasoning tokens.
    pub output_tokens: u64,
    /// Cached read subset of `input_tokens`.
    pub cached_input_tokens: u64,
    /// Cache creation subset of `input_tokens`.
    pub cache_write_input_tokens: u64,
    /// Reasoning output subset of `output_tokens`.
    pub reasoning_output_tokens: u64,
    /// Number of model calls executed during this interactive turn.
    pub model_calls: u64,
}

impl AiAntigravityAcpUsage {
    /// Decodes one reviewed in-band usage object with checked arithmetic and
    /// closed field validation.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Classified`] with [`Failure::UsageIncomplete`],
    /// [`Failure::UsageInvalid`], or [`Failure::ExecutionLimit`]. Never
    /// fabricates zeros for missing counters.
    pub fn decode(
        usage: &Value,
        expected_model: &str,
        maximum_model_calls: u64,
    ) -> Result<Self, ProviderError> {
        let Some(object) = usage.as_object() else {
            return Err(ProviderError::Classified(Failure::UsageIncomplete));
        };
        // Reject any unknown field (especially unknown token or billing fields)
        // — strict closed accounting schema.
        if object
            .keys()
            .any(|key| !ALLOWED_USAGE_FIELDS.contains(&key.as_str()))
        {
            return Err(ProviderError::Classified(Failure::UsageInvalid));
        }
        if object
            .get("usageIsIncomplete")
            .is_some_and(|flag| flag != &Value::Bool(false))
        {
            return Err(ProviderError::Classified(Failure::UsageIncomplete));
        }
        let invalid = || ProviderError::Classified(Failure::UsageInvalid);
        let counter = |key: &str| -> Result<u64, ProviderError> {
            object.get(key).and_then(Value::as_u64).ok_or_else(invalid)
        };

        let model = object
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if model != expected_model {
            return Err(invalid());
        }

        let input_tokens = counter("inputTokens")?;
        let output_tokens = counter("outputTokens")?;
        let cached_input_tokens = counter("cachedReadTokens")?;
        let cache_write_input_tokens = counter("cacheCreationTokens")?;
        let reasoning_output_tokens = counter("reasoningTokens")?;
        let total_tokens = counter("totalTokens")?;
        let model_calls = counter("modelCalls")?;

        if model_calls == 0 {
            return Err(invalid());
        }
        if model_calls > maximum_model_calls {
            return Err(ProviderError::Classified(Failure::ExecutionLimit));
        }
        if input_tokens > MAX_ANTIGRAVITY_USAGE_TOKENS
            || output_tokens > MAX_ANTIGRAVITY_USAGE_TOKENS
        {
            return Err(invalid());
        }
        let cache_sum = cached_input_tokens
            .checked_add(cache_write_input_tokens)
            .ok_or_else(invalid)?;
        if cache_sum > input_tokens || reasoning_output_tokens > output_tokens {
            return Err(invalid());
        }
        if input_tokens.checked_add(output_tokens) != Some(total_tokens) {
            return Err(invalid());
        }

        Ok(Self {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            reasoning_output_tokens,
            model_calls,
        })
    }
}

/// Cumulative usage deduplicator and monotonicity guard for one interactive turn.
pub(crate) struct AntigravityUsageTracker {
    expected_model: String,
    maximum_model_calls: u64,
    latest: Option<AiAntigravityAcpUsage>,
    emitted: bool,
}

impl AntigravityUsageTracker {
    pub(crate) fn new(expected_model: String, maximum_model_calls: u64) -> Self {
        Self {
            expected_model,
            maximum_model_calls,
            latest: None,
            emitted: false,
        }
    }

    /// Observes a cumulative in-band usage update notification, deduplicating
    /// identical snapshots and rejecting any retrograde counter drop.
    pub(crate) fn observe_cumulative(&mut self, usage: &Value) -> Result<(), ProviderError> {
        let parsed =
            AiAntigravityAcpUsage::decode(usage, &self.expected_model, self.maximum_model_calls)?;
        self.record_monotonic(parsed)
    }

    /// Finalizes authoritative usage at clean terminal completion, emitting it
    /// **exactly once** and requiring monotonicity against any earlier in-band
    /// cumulative updates.
    pub(crate) fn finalize_authoritative(
        &mut self,
        terminal_usage: &Value,
    ) -> Result<AiAntigravityAcpUsage, ProviderError> {
        if self.emitted {
            return Err(ProviderError::Classified(Failure::UsageInvalid));
        }
        let parsed = AiAntigravityAcpUsage::decode(
            terminal_usage,
            &self.expected_model,
            self.maximum_model_calls,
        )?;
        self.record_monotonic(parsed)?;
        self.emitted = true;
        Ok(parsed)
    }

    fn record_monotonic(&mut self, next: AiAntigravityAcpUsage) -> Result<(), ProviderError> {
        if let Some(prev) = self.latest {
            if prev == next {
                // Exact duplicate cumulative snapshot: deduplicate idempotently.
                return Ok(());
            }
            if next.input_tokens < prev.input_tokens
                || next.output_tokens < prev.output_tokens
                || next.cached_input_tokens < prev.cached_input_tokens
                || next.cache_write_input_tokens < prev.cache_write_input_tokens
                || next.reasoning_output_tokens < prev.reasoning_output_tokens
                || next.model_calls < prev.model_calls
            {
                return Err(ProviderError::Classified(Failure::UsageInvalid));
            }
        }
        self.latest = Some(next);
        Ok(())
    }
}
