//! Broker execution outcome normalization, safe-failure mapping, and output size budgeting.

use crate::{AiError, AiProviderToolCall, AiSourceTrust, DataClassification};

use super::super::super::application::OrmAiApplicationToolCallService;
use super::super::super::broker_support::{BrokerCallFailure, BrokerCallOutput};
use super::super::super::support::safe_failure_disclosure_fingerprint;
use super::super::super::types::{
    AiApplicationToolCallState, BrokerToolOutcome, ToolExecutionOutcome,
};

pub(super) struct BoundedBrokerOutcome {
    pub(super) outcome: BrokerToolOutcome,
    pub(super) outbound_bytes: usize,
}

impl OrmAiApplicationToolCallService {
    pub(super) fn bound_capability_broker_outcome(
        &self,
        provider_call: &AiProviderToolCall,
        outcome: Result<BrokerCallOutput, BrokerCallFailure>,
    ) -> Result<BoundedBrokerOutcome, AiError> {
        let BrokerToolOutcome {
            execution:
                ToolExecutionOutcome {
                    mut state,
                    mut model_output,
                    mut classification,
                    mut source_trust,
                    mut authorization_code,
                    mut policy_version,
                    mut authorization_state_digest,
                    mut application_audit_ref,
                    mut failure_code,
                },
            mut disclosure_fingerprint,
        } = match outcome {
            Ok(success) => BrokerToolOutcome {
                execution: ToolExecutionOutcome {
                    state: AiApplicationToolCallState::Completed,
                    model_output: success.output,
                    classification: success.classification,
                    source_trust: success.source_trust,
                    authorization_code: "allowed".to_owned(),
                    policy_version: success.policy_version,
                    authorization_state_digest: success.authorization_state_digest,
                    application_audit_ref: success.application_audit_ref,
                    failure_code: None,
                },
                disclosure_fingerprint: success.disclosure_fingerprint,
            },
            Err(error) => {
                let code = crate::classify_safe_application_tool_error(&error.error)
                    .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
                let (output, fingerprint) = error.model_failure(code);
                BrokerToolOutcome {
                    execution: ToolExecutionOutcome {
                        state: AiApplicationToolCallState::ExecutionFailed,
                        model_output: output,
                        classification: DataClassification::Public,
                        source_trust: AiSourceTrust::TrustedRuntime,
                        authorization_code: code.as_str().to_owned(),
                        policy_version: None,
                        authorization_state_digest: None,
                        application_audit_ref: None,
                        failure_code: Some(code),
                    },
                    disclosure_fingerprint: fingerprint,
                }
            }
        };
        let mut output_bytes =
            serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        if output_bytes.len() > self.limits.maximum_model_output_bytes {
            let code = crate::AiApplicationToolFailureCode::ResultBudgetExceeded;
            state = AiApplicationToolCallState::ExecutionFailed;
            model_output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
            classification = DataClassification::Public;
            source_trust = AiSourceTrust::TrustedRuntime;
            authorization_code = code.as_str().to_owned();
            policy_version = None;
            authorization_state_digest = None;
            application_audit_ref = None;
            failure_code = Some(code);
            disclosure_fingerprint = safe_failure_disclosure_fingerprint();
            output_bytes =
                serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        }
        let outbound_bytes = output_bytes
            .len()
            .checked_add(provider_call.call_id().len())
            .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
            .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?;

        Ok(BoundedBrokerOutcome {
            outcome: BrokerToolOutcome {
                execution: ToolExecutionOutcome {
                    state,
                    model_output,
                    classification,
                    source_trust,
                    authorization_code,
                    policy_version,
                    authorization_state_digest,
                    application_audit_ref,
                    failure_code,
                },
                disclosure_fingerprint,
            },
            outbound_bytes,
        })
    }
}
