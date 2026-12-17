use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::providers::harness_tolerance::tolerates_unknown_fields;
use crate::{AiProviderFailureCategory as Failure, ProviderError};

use super::protocol::identifier;

/// Protocol/storage sanity bound, deliberately independent of request estimates.
pub(in crate::providers) const MAX_USAGE_TOKENS: u64 = 1_000_000_000_000;

const KNOWN_USAGE_FIELDS: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "cache_creation",
    "output_tokens_details",
    "server_tool_use",
    "service_tier",
    "inference_geo",
    "speed",
    "iterations",
    "fallback_credit",
];

const KNOWN_MODEL_USAGE_FIELDS: &[&str] = &[
    "inputTokens",
    "outputTokens",
    "cacheReadInputTokens",
    "cacheCreationInputTokens",
    "costUSD",
    "contextWindow",
    "maxOutputTokens",
    "webSearchRequests",
];

/// Complete prompt-level token usage decoded from Claude Code `result.usage`
/// and cross-checked against `result.modelUsage` and deduplicated
/// `assistant.message.usage` snapshots.
///
/// This reports provider counters, not billing authority or budget settlement.
/// `input_tokens` equals `raw_input + cached_input_tokens +
/// cache_write_input_tokens`. `reasoning_output_tokens` is always `0` because
/// Anthropic does not report thinking tokens separately and the adapter never
/// synthesizes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiClaudeCodeUsage {
    /// Total input tokens (`input_tokens + cache_read_input_tokens +
    /// cache_creation_input_tokens`).
    pub input_tokens: u64,
    /// Provider-reported output tokens.
    pub output_tokens: u64,
    /// Cache-read subset of `input_tokens`.
    pub cached_input_tokens: u64,
    /// Cache-creation / cache-write subset of `input_tokens`.
    pub cache_write_input_tokens: u64,
    /// Always `0`: Anthropic does not report thinking separately.
    pub reasoning_output_tokens: u64,
    /// Main-agent model rounds (`num_turns`) reported in this prompt.
    pub model_calls: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawUsageCounters {
    raw_input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

/// Deduplicates per-message `assistant.message.usage` snapshots by `message.id`
/// during one turn so multi-block assistant frames with the same `message.id`
/// are counted once, while enforcing the round ceiling and complete usage
/// evidence across every observed assistant message ID.
#[derive(Debug, Default)]
pub(in crate::providers) struct AssistantUsageTracker {
    by_message_id: BTreeMap<String, Option<RawUsageCounters>>,
}

impl AssistantUsageTracker {
    /// Registers an observed `assistant` `message.id` before emitting any
    /// content, enforcing `maximum_messages` even if no usage snapshot arrives.
    ///
    /// # Errors
    ///
    /// Rejects malformed message IDs or distinct message counts above
    /// `maximum_messages`.
    pub(in crate::providers) fn observe_message(
        &mut self,
        message_id: &str,
        maximum_messages: usize,
    ) -> Result<(), ProviderError> {
        if !identifier(message_id) {
            return Err(usage_invalid());
        }
        if !self.by_message_id.contains_key(message_id) {
            if self.by_message_id.len() >= maximum_messages {
                return Err(ProviderError::Classified(Failure::ExecutionLimit));
            }
            self.by_message_id.insert(message_id.to_owned(), None);
        }
        Ok(())
    }

    /// Records one `assistant.message.usage` snapshot keyed by `message.id`.
    ///
    /// # Errors
    ///
    /// Rejects malformed message IDs, non-object usage, unknown token counters,
    /// non-zero server tool usage, or regressive snapshots for the same
    /// `message.id`.
    pub(in crate::providers) fn record(
        &mut self,
        message_id: &str,
        usage: &Value,
        maximum_messages: usize,
    ) -> Result<(), ProviderError> {
        self.observe_message(message_id, maximum_messages)?;
        let counters = parse_usage_object(usage, false)?;
        if let Some(Some(previous)) = self.by_message_id.get(message_id) {
            // Multiple streamed/parallel blocks for the same Anthropic
            // message.id carry identical input/cache counters and monotonic
            // output_tokens.
            if counters.raw_input != previous.raw_input
                || counters.cache_read != previous.cache_read
                || counters.cache_write != previous.cache_write
                || counters.output < previous.output
            {
                return Err(usage_invalid());
            }
        }
        self.by_message_id
            .insert(message_id.to_owned(), Some(counters));
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::providers) fn unique_message_count(&self) -> usize {
        self.by_message_id.len()
    }

    fn summed_complete(&self) -> Result<RawUsageCounters, ProviderError> {
        if self.by_message_id.is_empty() {
            return Err(usage_incomplete());
        }
        let mut total = RawUsageCounters {
            raw_input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
        };
        for maybe_counters in self.by_message_id.values() {
            let Some(counters) = maybe_counters else {
                return Err(usage_incomplete());
            };
            total.raw_input = total
                .raw_input
                .checked_add(counters.raw_input)
                .ok_or_else(usage_invalid)?;
            total.output = total
                .output
                .checked_add(counters.output)
                .ok_or_else(usage_invalid)?;
            total.cache_read = total
                .cache_read
                .checked_add(counters.cache_read)
                .ok_or_else(usage_invalid)?;
            total.cache_write = total
                .cache_write
                .checked_add(counters.cache_write)
                .ok_or_else(usage_invalid)?;
        }
        Ok(total)
    }
}

/// Validates a partial usage object attached to a `stream_event`
/// (`message_start.message.usage` or `message_delta.usage`) so unknown token
/// counters or non-zero server tool usage cannot slip through silently.
pub(in crate::providers) fn validate_stream_usage_object(
    usage: &Value,
    require_input_tokens: bool,
) -> Result<(), ProviderError> {
    let map = usage.as_object().ok_or_else(usage_invalid)?;
    if !tolerates_unknown_fields(map, KNOWN_USAGE_FIELDS) {
        return Err(usage_invalid());
    }
    let _raw_input = parse_u64_field(map, "input_tokens", require_input_tokens)?;
    let output = parse_u64_field(map, "output_tokens", false)?;
    let _cache_read = parse_u64_field(map, "cache_read_input_tokens", false)?;
    let cache_write = parse_u64_field(map, "cache_creation_input_tokens", false)?;
    validate_usage_auxiliary_fields(map, output, cache_write)?;
    Ok(())
}

fn usage_incomplete() -> ProviderError {
    ProviderError::Classified(Failure::UsageIncomplete)
}

fn usage_invalid() -> ProviderError {
    ProviderError::Classified(Failure::UsageInvalid)
}

fn parse_u64_field(
    map: &Map<String, Value>,
    key: &str,
    required: bool,
) -> Result<u64, ProviderError> {
    match map.get(key) {
        Some(value) => value.as_u64().ok_or_else(usage_invalid),
        None if !required => Ok(0),
        None => Err(usage_incomplete()),
    }
}

fn parse_usage_object(
    usage: &Value,
    require_cache_fields: bool,
) -> Result<RawUsageCounters, ProviderError> {
    let map = usage.as_object().ok_or_else(usage_incomplete)?;
    if !tolerates_unknown_fields(map, KNOWN_USAGE_FIELDS) {
        return Err(usage_invalid());
    }
    let raw_input = parse_u64_field(map, "input_tokens", true)?;
    let output = parse_u64_field(map, "output_tokens", true)?;
    let cache_read = parse_u64_field(map, "cache_read_input_tokens", require_cache_fields)?;
    let cache_write = parse_u64_field(map, "cache_creation_input_tokens", require_cache_fields)?;

    validate_usage_auxiliary_fields(map, output, cache_write)?;

    Ok(RawUsageCounters {
        raw_input,
        output,
        cache_read,
        cache_write,
    })
}

fn validate_usage_auxiliary_fields(
    map: &Map<String, Value>,
    output: u64,
    cache_write: u64,
) -> Result<(), ProviderError> {
    if let Some(creation) = map.get("cache_creation")
        && !creation.is_null()
    {
        let creation_map = creation.as_object().ok_or_else(usage_invalid)?;
        if !tolerates_unknown_fields(
            creation_map,
            &["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"],
        ) {
            return Err(usage_invalid());
        }
        let five_min = parse_u64_field(creation_map, "ephemeral_5m_input_tokens", false)?;
        let one_hour = parse_u64_field(creation_map, "ephemeral_1h_input_tokens", false)?;
        if five_min.checked_add(one_hour) != Some(cache_write) {
            return Err(usage_invalid());
        }
    }

    if let Some(details) = map.get("output_tokens_details")
        && !details.is_null()
    {
        let details_map = details.as_object().ok_or_else(usage_invalid)?;
        if details_map
            .keys()
            .any(|key| key.as_str() != "thinking_tokens")
        {
            return Err(usage_invalid());
        }
        if let Some(thinking) = details_map.get("thinking_tokens") {
            let thinking_tokens = thinking.as_u64().ok_or_else(usage_invalid)?;
            if thinking_tokens > output {
                return Err(usage_invalid());
            }
        }
    }

    if let Some(server_tool_use) = map.get("server_tool_use")
        && !server_tool_use.is_null()
    {
        let tool_map = server_tool_use.as_object().ok_or_else(usage_invalid)?;
        if tool_map
            .keys()
            .any(|key| !matches!(key.as_str(), "web_search_requests" | "web_fetch_requests"))
        {
            return Err(ProviderError::Classified(Failure::ProtocolNativeTool));
        }
        for value in tool_map.values() {
            if value.as_u64() != Some(0) {
                return Err(ProviderError::Classified(Failure::ProtocolNativeTool));
            }
        }
    }

    if let Some(iterations) = map.get("iterations")
        && !iterations.is_null()
        && !iterations.as_array().is_some_and(Vec::is_empty)
    {
        return Err(usage_invalid());
    }
    if let Some(fallback_credit) = map.get("fallback_credit")
        && !fallback_credit.is_null()
    {
        return Err(usage_invalid());
    }

    if let Some(tier) = map.get("service_tier")
        && !tier.is_null()
        && !tier.is_string()
    {
        return Err(usage_invalid());
    }
    if let Some(geo) = map.get("inference_geo")
        && !geo.is_null()
        && !geo.is_string()
    {
        return Err(usage_invalid());
    }
    if let Some(speed) = map.get("speed")
        && !speed.is_null()
        && !speed.is_string()
    {
        return Err(usage_invalid());
    }
    Ok(())
}

impl AiClaudeCodeUsage {
    /// Decodes authoritative usage from a Claude Code `result` frame,
    /// cross-checking `result.usage` against `result.modelUsage` and any
    /// deduplicated `assistant.message.usage` snapshots.
    ///
    /// Rejects missing/incomplete counters, unknown token counters, any
    /// foreign model key in `result.modelUsage` (side-model drift), mismatched
    /// cross-checks, and protocol token/round ceilings. Token bounds are
    /// protocol sanity limits, never reservation estimates: turns exceeding a
    /// reservation estimate commit truthfully in full.
    ///
    /// # Errors
    ///
    /// Returns a content-free classified [`ProviderError`]. No missing counter
    /// silently becomes zero.
    pub fn decode(
        result: &Value,
        expected_model: &str,
        maximum_input_tokens: u64,
        maximum_output_tokens: u64,
        maximum_model_calls: u64,
    ) -> Result<Self, ProviderError> {
        Self::decode_with_tracker(
            result,
            expected_model,
            None,
            maximum_input_tokens,
            maximum_output_tokens,
            maximum_model_calls,
        )
    }

    pub(in crate::providers) fn decode_with_tracker(
        result: &Value,
        expected_model: &str,
        tracker: Option<&AssistantUsageTracker>,
        maximum_input_tokens: u64,
        maximum_output_tokens: u64,
        maximum_model_calls: u64,
    ) -> Result<Self, ProviderError> {
        let result_map = result.as_object().ok_or_else(usage_incomplete)?;
        let usage_value = result_map.get("usage").ok_or_else(usage_incomplete)?;
        let counters = parse_usage_object(usage_value, true)?;

        let model_calls = result_map
            .get("num_turns")
            .ok_or_else(usage_incomplete)?
            .as_u64()
            .ok_or_else(usage_invalid)?;
        if model_calls == 0 {
            return Err(usage_invalid());
        }
        if model_calls > maximum_model_calls {
            return Err(ProviderError::Classified(Failure::ExecutionLimit));
        }

        // total_cost_usd is informational only; validate numeric shape if present.
        if let Some(cost) = result_map.get("total_cost_usd")
            && !cost.is_null()
            && cost
                .as_f64()
                .is_none_or(|value| !value.is_finite() || value < 0.0)
        {
            return Err(usage_invalid());
        }

        // Cross-check result.modelUsage: exactly one key matching expected_model;
        // any foreign model key fails closed as side-model drift.
        let model_usage = result_map
            .get("modelUsage")
            .ok_or_else(usage_incomplete)?
            .as_object()
            .ok_or_else(usage_invalid)?;
        if model_usage.is_empty() {
            return Err(usage_incomplete());
        }
        if model_usage.len() != 1 || !model_usage.contains_key(expected_model) {
            return Err(ProviderError::Classified(Failure::ProtocolModelMismatch));
        }
        let row = model_usage
            .get(expected_model)
            .and_then(Value::as_object)
            .ok_or_else(usage_invalid)?;
        if !tolerates_unknown_fields(row, KNOWN_MODEL_USAGE_FIELDS) {
            return Err(usage_invalid());
        }
        let row_input = parse_u64_field(row, "inputTokens", true)?;
        let row_output = parse_u64_field(row, "outputTokens", true)?;
        let row_cache_read = parse_u64_field(row, "cacheReadInputTokens", true)?;
        let row_cache_write = parse_u64_field(row, "cacheCreationInputTokens", true)?;
        if let Some(web_search) = row.get("webSearchRequests")
            && !web_search.is_null()
            && web_search.as_u64() != Some(0)
        {
            return Err(ProviderError::Classified(Failure::ProtocolNativeTool));
        }
        if row_input != counters.raw_input
            || row_output != counters.output
            || row_cache_read != counters.cache_read
            || row_cache_write != counters.cache_write
        {
            return Err(usage_invalid());
        }

        // Cross-check deduplicated per-message assistant.message.usage snapshots.
        // Never skip the cross-check on an empty tracker or missing snapshot.
        if let Some(tracker) = tracker {
            let summed = tracker.summed_complete()?;
            if summed != counters {
                return Err(usage_invalid());
            }
        }

        let input_tokens = counters
            .raw_input
            .checked_add(counters.cache_read)
            .and_then(|subtotal| subtotal.checked_add(counters.cache_write))
            .ok_or_else(usage_invalid)?;
        if input_tokens > maximum_input_tokens || counters.output > maximum_output_tokens {
            return Err(usage_invalid());
        }

        Ok(Self {
            input_tokens,
            output_tokens: counters.output,
            cached_input_tokens: counters.cache_read,
            cache_write_input_tokens: counters.cache_write,
            reasoning_output_tokens: 0,
            model_calls,
        })
    }
}
