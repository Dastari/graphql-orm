//! Safe, bounded capability-broker failure outputs and their correction text.
use super::*;

/// A correction is selected only after loaded-capability authorization and a
/// failed local compile. It contains no model values, schema values or errors.
///
/// The two stale outcomes carry a fixed recovery instruction instead. Each is
/// a crate-authored constant selected by the exact safe error alone, so it
/// discloses nothing about the catalogue beyond the code it accompanies.
#[derive(Debug)]
pub(crate) struct BrokerCallFailure {
    pub(super) error: AiError,
    pub(super) correction: Option<BrokerCorrection>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BrokerCorrection {
    text: &'static str,
    disclosure_contract: &'static [u8],
}

const QUERY_PLAN_CORRECTION_CONTRACT: &[u8] = b"graphql-orm-ai/capability-query-plan-correction/v3";

const CAPABILITY_STALE_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. This capability changed after it was discovered or described, so its candidateReference, signatures, expanded types and loadedReference are no longer valid. Call discover again, describe the new candidate with its new candidateReference, then issue a new call using only the new signatures and loadedReference.",
    disclosure_contract: b"graphql-orm-ai/capability-stale-correction/v3",
};

const OPERATION_INVALID_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. Set operation to one operation name from the operations list of the describe result for this loadedReference, then issue a new call.",
    disclosure_contract: b"graphql-orm-ai/capability-operation-correction/v1",
};

const DISCOVERY_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Use a smaller maximumResults or narrower query. For a wide entity, browse level operations with its namespace, entity and limit 1, then describe an operation using its capabilityId and candidateReference.",
    disclosure_contract: b"graphql-orm-ai/capability-discovery-bytes/v2",
};

pub(super) const DEFERRED_DISCOVERY_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Retry discover with a smaller maximumResults. Use a narrower query or entityOrClass to identify one generated operation.",
    disclosure_contract: b"graphql-orm-ai/capability-deferred-discovery-bytes/v1",
};

const BROWSE_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Retry browse with the same offset and a smaller limit. For a wide entity use level operations with its namespace and entity.",
    disclosure_contract: b"graphql-orm-ai/capability-browse-bytes/v1",
};

const DESCRIBE_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Browse level operations with the same namespace and entity and limit 1. Describe the chosen operation using its capabilityId and candidateReference.",
    disclosure_contract: b"graphql-orm-ai/capability-describe-bytes/v2",
};

const TYPE_PAGE_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Retry describe_type with the same loadedReference, type and offset, and a smaller limit.",
    disclosure_contract: b"graphql-orm-ai/capability-type-bytes/v1",
};

const TYPE_UNKNOWN_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "That type is not defined for this operation. Use a name from the operation's inputTypes, select, or a select.<path> type listed by an expanded selection type, then issue a new call.",
    disclosure_contract: b"graphql-orm-ai/capability-type-correction/v1",
};

const CONSEQUENTIAL_UNROUTED_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. This run cannot request changes through the capability broker. Answer with the information you have, and tell the user the change needs a session that can request it.",
    disclosure_contract: b"graphql-orm-ai/capability-consequential-unrouted-correction/v1",
};

const SUBSCRIPTION_UNROUTED_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing waited or ran. This run cannot wait for events through the capability broker. Answer with the information you have, and tell the user that waiting for the event needs a session that can wait.",
    disclosure_contract: b"graphql-orm-ai/capability-subscription-unrouted-correction/v1",
};

const SELECTION_STALE_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. This run does not hold that candidate or loadedReference; it may have expired. Call discover to obtain a current candidate, describe it, then issue a new call with the returned loadedReference.",
    disclosure_contract: b"graphql-orm-ai/capability-selection-stale-correction/v1",
};

impl From<AiError> for BrokerCallFailure {
    fn from(error: AiError) -> Self {
        let correction = match &error {
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_STALE => {
                Some(CAPABILITY_STALE_CORRECTION)
            }
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_SELECTION_STALE => {
                Some(SELECTION_STALE_CORRECTION)
            }
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_OPERATION_INVALID => {
                Some(OPERATION_INVALID_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::DISCOVERY_BYTES_EXCEEDED =>
            {
                Some(DISCOVERY_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::BROWSE_BYTES_EXCEEDED =>
            {
                Some(BROWSE_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::DESCRIBE_BYTES_EXCEEDED =>
            {
                Some(DESCRIBE_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::TYPE_PAGE_BYTES_EXCEEDED =>
            {
                Some(TYPE_PAGE_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_TYPE_UNKNOWN => {
                Some(TYPE_UNKNOWN_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::AI_CAPABILITY_CONSEQUENTIAL_UNROUTED =>
            {
                Some(CONSEQUENTIAL_UNROUTED_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::AI_CAPABILITY_SUBSCRIPTION_UNROUTED =>
            {
                Some(SUBSCRIPTION_UNROUTED_CORRECTION)
            }
            _ => None,
        };
        Self { error, correction }
    }
}

impl BrokerCallFailure {
    pub(super) fn query_plan(
        error: AiError,
        schema: &serde_json::Value,
        plan: &serde_json::Value,
    ) -> Self {
        // Only compiler input failures are correctable. Never disclose details
        // for authorization, configuration, audit or execution failures.
        let correction = if matches!(&error, AiError::InvalidInput(_)) {
            let unsupported = |field: &str| {
                plan.get(field)
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|values| {
                        values.keys().any(|key| {
                            schema
                                .get("properties")
                                .and_then(|p| p.get(field))
                                .and_then(|p| p.get("properties"))
                                .and_then(|p| p.get(key))
                                .is_none()
                        })
                    })
            };
            let text = if unsupported("relationshipMaximumItems") {
                "Remove relationshipMaximumItems entries for paths whose select type lists no maximumItems. If none lists one, send relationshipMaximumItems as an empty array. Use the listed relationship arguments for connection paging; do not add a collection bound. Issue a new corrected call."
            } else if unsupported("relationshipArguments") {
                "Remove relationshipArguments entries for paths whose select type lists no arguments. Use only the listed argument names and types, then issue a new corrected call."
            } else {
                "The query was not executed. Compare the plan with the operation's signature and expanded types: use only its exact selection paths, argument types and paging limits, omit unsupported bounds, then issue a new corrected call."
            };
            Some(BrokerCorrection {
                text,
                disclosure_contract: QUERY_PLAN_CORRECTION_CONTRACT,
            })
        } else {
            None
        };
        Self { error, correction }
    }

    pub(crate) fn provider_failure(
        &self,
        maximum_bytes: usize,
    ) -> (
        crate::AiApplicationToolFailureCode,
        serde_json::Value,
        String,
    ) {
        use crate::AiApplicationToolFailureCode;
        let code = crate::classify_safe_application_tool_error(&self.error)
            .unwrap_or(AiApplicationToolFailureCode::ToolUnavailable);
        let (output, fingerprint) = self.model_failure(code);
        if serde_json::to_vec(&output).is_ok_and(|bytes| bytes.len() <= maximum_bytes) {
            (code, output, fingerprint)
        } else {
            let code = AiApplicationToolFailureCode::ResultBudgetExceeded;
            (
                code,
                crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                safe_failure_disclosure_fingerprint(),
            )
        }
    }

    fn model_failure(
        &self,
        code: crate::AiApplicationToolFailureCode,
    ) -> (serde_json::Value, String) {
        let mut output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
        let fingerprint = if let Some(correction) = self.correction {
            output["version"] = json!(2);
            output["correction"] = json!(correction.text);
            hex::encode(Sha256::digest(correction.disclosure_contract))
        } else {
            safe_failure_disclosure_fingerprint()
        };
        (output, fingerprint)
    }
}

#[cfg(test)]
mod broker_correction_tests {
    use super::*;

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
    fn broker_metadata_errors_carry_bounded_provider_recovery_instructions() {
        use crate::capability_delivery::{
            BROWSE_BYTES_EXCEEDED, DESCRIBE_BYTES_EXCEEDED, DISCOVERY_BYTES_EXCEEDED,
            TYPE_PAGE_BYTES_EXCEEDED,
        };
        for (message, expected) in [
            (DISCOVERY_BYTES_EXCEEDED, "smaller maximumResults"),
            (BROWSE_BYTES_EXCEEDED, "same offset and a smaller limit"),
            (
                DESCRIBE_BYTES_EXCEEDED,
                "its capabilityId and candidateReference",
            ),
            (
                TYPE_PAGE_BYTES_EXCEEDED,
                "same loadedReference, type and offset",
            ),
            (crate::AI_CAPABILITY_STALE, "Call discover again"),
        ] {
            let failure = BrokerCallFailure::from(AiError::InvalidInput(message.to_owned()));
            let code = crate::classify_safe_application_tool_error(&failure.error).unwrap();
            let (output, _) = failure.model_failure(code);
            assert!(output["correction"].as_str().unwrap().contains(expected));
            let bytes = serde_json::to_vec(&output).unwrap().len();
            assert!(bytes <= 1024);
            eprintln!("{message}: {bytes} provider error JSON bytes");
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
                "capability changed",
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
}
