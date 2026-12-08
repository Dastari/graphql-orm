//! Capability-broker failure correction envelopes, metadata outputs, and fingerprints.

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{AiError, AiSourceTrust, DataClassification};

use super::support::{canonical_json_hash, safe_failure_disclosure_fingerprint};

/// A correction is selected only after loaded-capability authorization and a
/// failed local compile. It contains no model values, schema values or errors.
///
/// The two stale outcomes carry a fixed recovery instruction instead. Each is
/// a crate-authored constant selected by the exact safe error alone, so it
/// discloses nothing about the catalogue beyond the code it accompanies.
pub(super) struct BrokerCallFailure {
    pub(super) error: AiError,
    pub(super) correction: Option<BrokerCorrection>,
}

#[derive(Clone, Copy)]
pub(super) struct BrokerCorrection {
    pub(super) text: &'static str,
    pub(super) disclosure_contract: &'static [u8],
}

const QUERY_PLAN_CORRECTION_CONTRACT: &[u8] = b"graphql-orm-ai/capability-query-plan-correction/v3";

const CAPABILITY_STALE_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. The published capability catalogue changed after this capability was discovered or described, so its candidateFingerprint, signatures, expanded types and loadedReference are no longer valid. Call discover again, describe the new candidate, then issue a new call using only the new signatures and loadedReference.",
    disclosure_contract: b"graphql-orm-ai/capability-stale-correction/v2",
};

const OPERATION_INVALID_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. Set operation to one operation name from the operations list of the describe result for this loadedReference, then issue a new call.",
    disclosure_contract: b"graphql-orm-ai/capability-operation-correction/v1",
};

const TYPE_UNKNOWN_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "That type is not defined for this operation. Use a name from the operation's inputTypes, select, or a select.<path> type listed by an expanded selection type, then issue a new call.",
    disclosure_contract: b"graphql-orm-ai/capability-type-correction/v1",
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
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_TYPE_UNKNOWN => {
                Some(TYPE_UNKNOWN_CORRECTION)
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

    pub(super) fn model_failure(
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

pub(super) struct BrokerCallOutput {
    pub(super) output: serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) source_trust: AiSourceTrust,
    pub(super) disclosure_fingerprint: String,
    pub(super) policy_version: Option<String>,
    pub(super) authorization_state_digest: Option<String>,
    pub(super) application_audit_ref: Option<String>,
}

impl BrokerCallOutput {
    pub(super) fn metadata(
        output: serde_json::Value,
        disclosure_fingerprint: String,
    ) -> Result<Self, AiError> {
        let authorization_state_digest = canonical_json_hash(&json!({
            "contract": "graphql-orm-ai/capability-broker-metadata-authorization/v1",
            "disclosureFingerprint": &disclosure_fingerprint,
            "output": &output,
        }))?;
        Ok(Self {
            output,
            classification: DataClassification::Public,
            source_trust: AiSourceTrust::TrustedRuntime,
            disclosure_fingerprint,
            policy_version: Some("capability-broker-metadata-v1".to_owned()),
            authorization_state_digest: Some(authorization_state_digest),
            application_audit_ref: None,
        })
    }
}

/// Plan schema describe returns for one brokered static tool: its reviewed
/// argument schema under `arguments`, and an empty `selections` list because
/// its document and result are fixed.
pub(super) fn brokered_static_plan_schema(
    descriptor: &crate::AiToolDescriptor,
) -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "arguments": descriptor.argument_schema,
            "selections": {
                "type": "array",
                "maxItems": 0,
                "description": "This capability returns a fixed result. Send an empty list.",
            },
        },
        "required": ["arguments", "selections"],
        "additionalProperties": false,
    })
}

pub(super) fn broker_disclosure_fingerprint(
    operation: crate::AiCapabilityBrokerOperation,
) -> String {
    hex::encode(Sha256::digest(match operation {
        crate::AiCapabilityBrokerOperation::Discover => {
            b"graphql-orm-ai/capability-broker-discover/v2".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Describe => {
            b"graphql-orm-ai/capability-broker-describe/v2".as_slice()
        }
        crate::AiCapabilityBrokerOperation::DescribeType => {
            b"graphql-orm-ai/capability-broker-describe-type/v1".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Execute => {
            b"graphql-orm-ai/capability-broker-execute/v1".as_slice()
        }
    }))
}
