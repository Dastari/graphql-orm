//! Tool execution result validation, disclosure evaluation, and error mapping.

use super::super::{AiRuntime, AiToolExecutionResult};
use crate::{
    AiError, AiToolAuthorizationDecision, AiToolDescriptor, ToolExecutionError, ToolGraphqlResponse,
};

impl AiRuntime {
    pub(in crate::runtime) fn finish_tool_execution(
        &self,
        descriptor: &AiToolDescriptor,
        disclosure_schema: &crate::AiDisclosureSchema,
        response: ToolGraphqlResponse,
        authorization: AiToolAuthorizationDecision,
    ) -> Result<AiToolExecutionResult, AiError> {
        if response.error_codes.len() > 32
            || response.error_codes.iter().any(|code| {
                code.is_empty()
                    || code.len() > 100
                    || !code.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            || response
                .application_audit_ref
                .as_ref()
                .is_some_and(|reference| {
                    reference.is_empty()
                        || reference.len() > 1_024
                        || !reference.bytes().all(|byte| byte.is_ascii_graphic())
                })
        {
            return Err(AiError::ToolExecutionFailed);
        }
        let response_bytes = serde_json::to_vec(&response.data)
            .map_err(|_| AiError::ToolExecutionFailed)?
            .len() as u64;
        if response_bytes > descriptor.maximum_result_bytes {
            return Err(AiError::ResultBudgetExceeded);
        }
        let mut disclosure = disclosure_schema
            .evaluate_graphql_with_record_limit(&response.data, descriptor.maximum_result_records)
            .map_err(Self::map_disclosure_error)?;
        if let Some(media) = &descriptor.result_media {
            disclosure.maximum_classification = disclosure
                .maximum_classification
                .max(media.classification());
        }
        Ok(AiToolExecutionResult {
            response,
            disclosure,
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    pub(super) fn map_disclosure_error(error: crate::AiDisclosureError) -> AiError {
        match error {
            crate::AiDisclosureError::ListLimitExceeded
            | crate::AiDisclosureError::RecordLimitExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }

    pub(in crate::runtime) fn map_tool_execution_error(error: ToolExecutionError) -> AiError {
        match error {
            ToolExecutionError::RejectedBeforeExecution(proof) => {
                AiError::ToolRejectedBeforeExecution(proof)
            }
            ToolExecutionError::Reauthorization => AiError::ReauthorizationFailed,
            ToolExecutionError::Authorization => AiError::Forbidden,
            ToolExecutionError::ResultBudgetExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }
}
