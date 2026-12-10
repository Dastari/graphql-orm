use serde_json::{Value, json};

use super::AiGrokAcpUsage;

fn usage() -> Value {
    let row = json!({"inputTokens":100,"outputTokens":20,"totalTokens":120,"cachedReadTokens":30,"cacheCreationTokens":10,"reasoningTokens":5,"modelCalls":2});
    let mut all = row.clone();
    all["numTurns"] = json!(2);
    all["modelUsage"] = json!({"reviewed-model":row});
    all
}

#[test]
fn extended_rounds_account_fully_and_failures_have_closed_categories() {
    use crate::AiProviderFailureCategory as Category;
    let mut value = usage();
    value["modelCalls"] = json!(256);
    value["numTurns"] = json!(256);
    value["modelUsage"]["reviewed-model"]["modelCalls"] = json!(256);
    assert_eq!(
        AiGrokAcpUsage::decode(&value, "reviewed-model", 100, 20, 256)
            .unwrap()
            .model_calls,
        256
    );
    assert_eq!(
        AiGrokAcpUsage::decode(&value, "reviewed-model", 100, 20, 16)
            .unwrap_err()
            .safe_category(),
        Category::ExecutionLimit
    );
    value["usageIsIncomplete"] = json!(true);
    assert_eq!(
        AiGrokAcpUsage::decode(&value, "reviewed-model", 100, 20, 256)
            .unwrap_err()
            .safe_category(),
        Category::UsageIncomplete
    );
    value["usageIsIncomplete"] = json!(false);
    value["totalTokens"] = json!(0);
    assert_eq!(
        AiGrokAcpUsage::decode(&value, "reviewed-model", 100, 20, 256)
            .unwrap_err()
            .safe_category(),
        Category::UsageInvalid
    );
}

#[test]
fn prompt_usage_preserves_full_input_and_rejects_uncertainty() {
    let valid = usage();
    let decoded = AiGrokAcpUsage::decode(&valid, "reviewed-model", 100, 20, 2).unwrap();
    assert_eq!(decoded.input_tokens, 100);
    assert_eq!(decoded.cached_input_tokens, 30);
    assert!(AiGrokAcpUsage::decode(&valid, "wrong-model", 100, 20, 2).is_err());
    assert!(AiGrokAcpUsage::decode(&valid, "reviewed-model", 100, 19, 2).is_err());
    assert!(AiGrokAcpUsage::decode(&valid, "reviewed-model", 100, 20, 1).is_err());
    for (key, value) in [
        ("usageIsIncomplete", json!(true)),
        ("totalTokens", json!(121)),
        ("inputTokens", Value::Null),
        ("numTurns", json!(3)),
        ("cachedReadTokens", json!(101)),
        ("reasoningTokens", json!(21)),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        assert!(AiGrokAcpUsage::decode(&bad, "reviewed-model", 100, 20, 2).is_err());
    }
    let mut drift = valid;
    drift["modelUsage"]["reviewed-model"]["outputTokens"] = json!(19);
    assert!(AiGrokAcpUsage::decode(&drift, "reviewed-model", 100, 20, 2).is_err());
}
