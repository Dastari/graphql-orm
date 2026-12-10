//! Binding validation, session/access rehydration, protection policy resolution, and call keys.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApplicationToolFailureCode, AiContentProtectionPolicy, AiError, AiProviderCallResult,
    AiProviderToolCall, AiRunLease, AiSessionAction, AiToolCallId,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{canonical_json_hash, provider_call_key, validate_session_binding};
use super::super::types::{AiApplicationToolCallContext, AiToolResultEgressRoute};

pub(super) struct PreparedUnexecutedFailure<'a> {
    pub(super) context: AiApplicationToolCallContext,
    pub(super) provider_call: &'a AiProviderToolCall,
    pub(super) code: AiApplicationToolFailureCode,
    pub(super) owner_principal_kind: String,
    pub(super) owner_subject: String,
    pub(super) policy: AiContentProtectionPolicy,
    pub(super) id: AiToolCallId,
    pub(super) provider_call_key: String,
    pub(super) argument_hash: String,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn prepare_unexecuted_failure<'a>(
        &self,
        lease: &AiRunLease,
        provider_result: &'a AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: &AiToolResultEgressRoute,
        mut code: AiApplicationToolFailureCode,
        native_preflight: bool,
    ) -> Result<PreparedUnexecutedFailure<'a>, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let encoded_arguments = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if encoded_arguments.len() > self.limits.maximum_argument_bytes {
            if native_preflight {
                return Err(AiError::InvalidInput(
                    "tool arguments exceed the configured limit".to_owned(),
                ));
            }
            code = AiApplicationToolFailureCode::InvalidArguments;
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        let scope_allowed = self
            .runtime
            .access_policy()
            .can_access_scope(
                principal.principal(),
                &context.scope,
                AiSessionAction::Write,
            )
            .await
            .is_allowed();
        let session_allowed = self
            .runtime
            .access_policy()
            .can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
            .await
            .is_allowed();
        if !scope_allowed || !session_allowed {
            if native_preflight {
                return Err(AiError::Forbidden);
            }
            code = AiApplicationToolFailureCode::AuthorizationDenied;
        }
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }
        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        Ok(PreparedUnexecutedFailure {
            context,
            provider_call,
            code,
            owner_principal_kind: session.owner_principal_kind,
            owner_subject: session.owner_subject,
            policy,
            id,
            provider_call_key,
            argument_hash,
        })
    }
}
