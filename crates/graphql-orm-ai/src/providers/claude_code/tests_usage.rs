use serde_json::json;

use crate::AiProviderFailureCategory as Failure;
use crate::providers::claude_code::{AiClaudeCodeUsage, AssistantUsageTracker, MAX_USAGE_TOKENS};

fn sample_result(
    model: &str,
    raw_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    num_turns: u64,
) -> serde_json::Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "num_turns": num_turns,
        "total_cost_usd": 0.0123,
        "usage": {
            "input_tokens": raw_input,
            "output_tokens": output,
            "cache_read_input_tokens": cache_read,
            "cache_creation_input_tokens": cache_write,
            "cache_creation": {
                "ephemeral_5m_input_tokens": cache_write,
                "ephemeral_1h_input_tokens": 0
            },
            "service_tier": "standard"
        },
        "modelUsage": {
            model: {
                "inputTokens": raw_input,
                "outputTokens": output,
                "cacheReadInputTokens": cache_read,
                "cacheCreationInputTokens": cache_write,
                "costUSD": 0.0123,
                "contextWindow": 200000,
                "maxOutputTokens": 64000
            }
        }
    })
}

#[test]
fn usage_arithmetic_and_deduplicated_assistant_cross_check() {
    let result = sample_result("claude-sonnet-4-6", 1200, 8000, 2500, 450, 2);
    let mut tracker = AssistantUsageTracker::default();
    // Same message.id emitted twice (e.g. text + tool_use blocks); counted once!
    tracker
        .record(
            "msg_01",
            &json!({
                "input_tokens": 500,
                "output_tokens": 100,
                "cache_read_input_tokens": 3000,
                "cache_creation_input_tokens": 2000
            }),
            8,
        )
        .unwrap();
    tracker
        .record(
            "msg_01",
            &json!({
                "input_tokens": 500,
                "output_tokens": 200,
                "cache_read_input_tokens": 3000,
                "cache_creation_input_tokens": 2000
            }),
            8,
        )
        .unwrap();
    tracker
        .record(
            "msg_02",
            &json!({
                "input_tokens": 700,
                "output_tokens": 250,
                "cache_read_input_tokens": 5000,
                "cache_creation_input_tokens": 500
            }),
            8,
        )
        .unwrap();
    assert_eq!(tracker.unique_message_count(), 2);

    let decoded = AiClaudeCodeUsage::decode_with_tracker(
        &result,
        "claude-sonnet-4-6",
        Some(&tracker),
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap();
    assert_eq!(decoded.input_tokens, 1200 + 8000 + 2500);
    assert_eq!(decoded.cached_input_tokens, 8000);
    assert_eq!(decoded.cache_write_input_tokens, 2500);
    assert_eq!(decoded.output_tokens, 450);
    assert_eq!(decoded.reasoning_output_tokens, 0);
    assert_eq!(decoded.model_calls, 2);
}

#[test]
fn usage_refuses_foreign_model_unknown_token_counter_and_mismatch() {
    // Foreign side-model in modelUsage fails closed.
    let mut foreign = sample_result("claude-sonnet-4-6", 100, 200, 50, 40, 1);
    foreign["modelUsage"]["claude-haiku-4-5"] = json!({
        "inputTokens": 10,
        "outputTokens": 5,
        "cacheReadInputTokens": 0,
        "cacheCreationInputTokens": 0
    });
    let err = AiClaudeCodeUsage::decode(
        &foreign,
        "claude-sonnet-4-6",
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap_err();
    assert_eq!(err.safe_category(), Failure::ProtocolModelMismatch);

    // Unknown token counter in result.usage fails closed.
    let mut extra_counter = sample_result("claude-sonnet-4-6", 100, 200, 50, 40, 1);
    extra_counter["usage"]["extra_billable_tokens"] = json!(99);
    let err = AiClaudeCodeUsage::decode(
        &extra_counter,
        "claude-sonnet-4-6",
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap_err();
    assert_eq!(err.safe_category(), Failure::UsageInvalid);

    // Mismatched deduplicated assistant sum fails closed.
    let mut tracker = AssistantUsageTracker::default();
    tracker
        .record(
            "msg_01",
            &json!({
                "input_tokens": 100,
                "output_tokens": 39, // off by 1 from result.usage
                "cache_read_input_tokens": 200,
                "cache_creation_input_tokens": 50
            }),
            8,
        )
        .unwrap();
    let base = sample_result("claude-sonnet-4-6", 100, 200, 50, 40, 1);
    let err = AiClaudeCodeUsage::decode_with_tracker(
        &base,
        "claude-sonnet-4-6",
        Some(&tracker),
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap_err();
    assert_eq!(err.safe_category(), Failure::UsageInvalid);

    // Non-zero server_tool_use fails closed as ProtocolNativeTool.
    let mut native_search = sample_result("claude-sonnet-4-6", 100, 200, 50, 40, 1);
    native_search["usage"]["server_tool_use"] = json!({"web_search_requests": 1});
    let err = AiClaudeCodeUsage::decode(
        &native_search,
        "claude-sonnet-4-6",
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap_err();
    assert_eq!(err.safe_category(), Failure::ProtocolNativeTool);

    // Exceeding maximum_model_calls fails closed as ExecutionLimit.
    let over_turns = sample_result("claude-sonnet-4-6", 100, 200, 50, 40, 9);
    let err = AiClaudeCodeUsage::decode(
        &over_turns,
        "claude-sonnet-4-6",
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap_err();
    assert_eq!(err.safe_category(), Failure::ExecutionLimit);

    // Empty tracker must NOT skip cross-check (fails closed as UsageIncomplete).
    let empty_tracker = AssistantUsageTracker::default();
    let err = AiClaudeCodeUsage::decode_with_tracker(
        &base,
        "claude-sonnet-4-6",
        Some(&empty_tracker),
        MAX_USAGE_TOKENS,
        MAX_USAGE_TOKENS,
        8,
    )
    .unwrap_err();
    assert_eq!(err.safe_category(), Failure::UsageIncomplete);
}
