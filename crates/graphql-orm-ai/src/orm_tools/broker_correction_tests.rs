//! Unit tests for closed capability-broker correction envelopes.

use serde_json::json;

use crate::AiError;

use super::broker_support::BrokerCallFailure;
use super::support::safe_failure_disclosure_fingerprint;

#[test]
fn plan_corrections_are_closed_and_do_not_echo_model_or_error_values() {
    let schema = json!({"properties": {
        "relationshipMaximumItems": {"properties": {}},
        "relationshipArguments": {"properties": {"items": {}}}
    }});
    for (plan, expected) in [
        (
            json!({"relationshipMaximumItems": {"private-value": 12}}),
            "send relationshipMaximumItems as an empty array",
        ),
        (
            json!({"relationshipArguments": {"private-value": {}}}),
            "Remove relationshipArguments entries",
        ),
        (json!({"selections": ["private-value"]}), "Compare the plan"),
    ] {
        let failure = BrokerCallFailure::query_plan(
            AiError::InvalidInput("private-error".to_owned()),
            &schema,
            &plan,
        );
        let (output, fingerprint) =
            failure.model_failure(crate::AiApplicationToolFailureCode::InvalidArguments);
        assert_eq!(output["version"], 2);
        assert!(output["correction"].as_str().unwrap().contains(expected));
        assert!(!output.to_string().contains("private-"));
        assert_ne!(fingerprint, safe_failure_disclosure_fingerprint());
        assert!(output.to_string().len() < 1024);
    }
}

#[test]
fn stale_outcomes_carry_distinct_codes_and_fixed_recovery_instructions() {
    use crate::AiApplicationToolFailureCode as Code;
    let mut seen = std::collections::BTreeSet::new();
    for (message, expected_code, expected) in [
        (
            crate::AI_CAPABILITY_STALE,
            Code::CapabilityStale,
            "catalogue changed",
        ),
        (
            crate::AI_CAPABILITY_SELECTION_STALE,
            Code::SelectionStale,
            "does not hold",
        ),
    ] {
        let failure = BrokerCallFailure::from(AiError::InvalidInput(message.to_owned()));
        let code = crate::classify_safe_application_tool_error(&failure.error)
            .expect("stale outcomes are model-visible");
        assert_eq!(code, expected_code);
        let (output, fingerprint) = failure.model_failure(code);
        assert_eq!(output["code"], expected_code.as_str());
        assert_eq!(output["retryable"], true);
        assert_eq!(output["version"], 2);
        let correction = output["correction"].as_str().unwrap();
        assert!(correction.contains(expected), "{correction}");
        assert!(correction.contains("discover"));
        assert!(output.to_string().len() < 1024);
        assert_ne!(fingerprint, safe_failure_disclosure_fingerprint());
        assert!(seen.insert(fingerprint));
        assert!(seen.insert(output["code"].to_string()));
    }
    // Other safe input failures keep the plain envelope.
    let failure = BrokerCallFailure::from(AiError::InvalidInput("other".to_owned()));
    assert!(failure.correction.is_none());
}

#[test]
fn non_input_failures_keep_the_existing_closed_envelope() {
    for error in [
        AiError::Forbidden,
        AiError::PersistenceFailed,
        AiError::ToolExecutionFailed,
    ] {
        let failure =
            BrokerCallFailure::query_plan(error, &json!({}), &json!({"private-value": 1}));
        let code = crate::classify_safe_application_tool_error(&failure.error)
            .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
        let (output, fingerprint) = failure.model_failure(code);
        assert_eq!(
            output,
            crate::AiApplicationToolFailureEnvelope::new(code).to_json()
        );
        assert_eq!(fingerprint, safe_failure_disclosure_fingerprint());
    }
}
