use serde_json::{Value, json};

use super::support::{condition_matches, source_state_is_invalid};
use crate::{AiError, AiGraphqlSubscriptionCondition};

fn condition(operator: &str, value: Value) -> AiGraphqlSubscriptionCondition {
    serde_json::from_value(json!({
        "field": "sequence",
        "operator": operator,
        "value": value,
    }))
    .expect("condition should deserialize")
}

#[test]
fn ordered_conditions_preserve_integers_above_f64_precision() {
    let data = json!({"Event": {"sequence": 9_007_199_254_740_993_u64}});
    assert!(
        condition_matches(
            "Event",
            Some(&condition("greater_than", json!(9_007_199_254_740_992_u64),)),
            &data,
        )
        .expect("exact integer comparison should succeed")
    );
    assert!(
        !condition_matches(
            "Event",
            Some(&condition("equal", json!(9_007_199_254_740_992_u64))),
            &data,
        )
        .expect("exact equality should succeed")
    );
}

#[test]
fn malformed_source_state_is_quarantined_not_retried() {
    for error in [
        crate::AiSubscriptionSourceError::InvalidPosition,
        crate::AiSubscriptionSourceError::InvalidEvent,
        crate::AiSubscriptionSourceError::LimitExceeded,
    ] {
        assert!(source_state_is_invalid(&error));
    }
    assert!(!source_state_is_invalid(
        &crate::AiSubscriptionSourceError::Unavailable
    ));
}

#[test]
fn condition_rejects_unknown_or_non_scalar_shape() {
    let missing = json!({"Event": {"other": 1}});
    assert!(matches!(
        condition_matches("Event", Some(&condition("equal", json!(1))), &missing,),
        Err(AiError::ToolExecutionFailed)
    ));
    let composite = json!({"Event": {"sequence": {"nested": 1}}});
    assert!(matches!(
        condition_matches(
            "Event",
            Some(&condition("greater_than", json!(1))),
            &composite,
        ),
        Err(AiError::ToolExecutionFailed)
    ));
}
