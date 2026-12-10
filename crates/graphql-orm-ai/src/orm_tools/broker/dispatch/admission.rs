//! Pre-start broker binding validation, session check, principal rehydration, and policy resolution.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{AiError, AiProviderCallResult, AiProviderToolCall, AiRunLease};

use super::super::super::application::OrmAiApplicationToolCallService;
use super::super::super::support::validate_session_binding;
use super::super::super::types::{AiApplicationToolCallContext, AiToolResultEgressRoute};

pub(super) struct AdmittedBrokerCall<'a> {
    pub(super) provider_call: &'a AiProviderToolCall,
    pub(super) operation: crate::AiCapabilityBrokerOperation,
    pub(super) session: AiSessionRecord,
    pub(super) policy: crate::AiContentProtectionPolicy,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn admit_capability_broker_call<'a>(
        &self,
        lease: &AiRunLease,
        provider_result: &'a AiProviderCallResult,
        context: &AiApplicationToolCallContext,
        route: &AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AdmittedBrokerCall<'a>, AiError> {
        self.validate_outer_binding(lease, provider_result, context, route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let operation = crate::AiCapabilityBrokerOperation::from_tool_id(provider_call.tool_id())
            .ok_or(AiError::Forbidden)?;
        let expected = delivery
            .broker_definition(operation)
            .ok_or(AiError::Forbidden)?;
        let offered = provider_result
            .request_snapshot()
            .tools
            .iter()
            .filter(|definition| definition.tool_id == operation.tool_id())
            .collect::<Vec<_>>();
        if offered.len() != 1
            || *offered[0] != expected
            || provider_call.tool_fingerprint() != expected.fingerprint
        {
            return Err(AiError::Forbidden);
        }
        let argument_bytes = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        Ok(AdmittedBrokerCall {
            provider_call,
            operation,
            session,
            policy,
        })
    }
}
