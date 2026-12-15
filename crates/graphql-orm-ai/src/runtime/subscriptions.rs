//! Compiled GraphQL subscription preauthorization and event validation.

use agql_auth::PrincipalReference;

use crate::{AiError, AiToolDescriptor, ToolGraphqlRequest, ToolGraphqlResponse};

use super::tool_execution::effective_approval_requirement;
use super::types::{AiRuntime, AiToolExecutionResult, AiToolPreauthorization};

impl AiRuntime {
    /// Decides whether the current principal may observe one compiled
    /// subscription.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::RuntimeNotReady`] while the start gate is closed and
    /// [`AiError::PersistenceFailed`] while the identity service is
    /// unavailable: nothing was decided, and a durable wait may ask again.
    /// Every other failure is the refusal [`AiError::Forbidden`].
    pub(crate) async fn preauthorize_compiled_subscription(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<AiToolPreauthorization, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        if !self
            .generated_graphql_target_policy
            .allows_subscription(descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.graphql_contract.as_ref() != Some(&request.contract)
        {
            return Err(AiError::Forbidden);
        }
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize_durable(principal_reference, descriptor, request)
            .await?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(descriptor, &authorization),
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    pub(crate) fn validate_compiled_subscription_event(
        &self,
        descriptor: &AiToolDescriptor,
        disclosure_schema: &crate::AiDisclosureSchema,
        response: ToolGraphqlResponse,
        authorization: &AiToolPreauthorization,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self
            .generated_graphql_target_policy
            .allows_subscription(descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || authorization.tool_fingerprint != descriptor.fingerprint
            || response.error_codes.len() > 32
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
            policy_version: authorization.policy_version.clone(),
            authorization_state_digest: authorization.authorization_state_digest.clone(),
        })
    }
}
