//! Validation, session/access binding, capability preauthorization, and provenance preparation.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApprovalRule, AiContentProtectionPolicy, AiError, AiPreparedGraphqlMutation,
    AiProviderCallResult, AiProviderToolCall, AiRunLease, AiToolCallId, AiToolDescriptor,
    AiToolExecutionProvenance, AiToolOperationDomain, AiToolOperationKind, AiToolRisk,
    GraphqlInvocationContext, ToolGraphqlRequest, ToolMaturity,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{
    build_tool_request, canonical_json_hash, provider_call_key, validate_session_binding,
};
use super::super::types::{
    AiApplicationToolCallContext, AiToolResultEgressRoute, UnapprovedToolMode,
};

pub(super) struct PreparedUnapprovedCall {
    pub(super) context: AiApplicationToolCallContext,
    pub(super) owner_principal_kind: String,
    pub(super) owner_subject: String,
    pub(super) policy: AiContentProtectionPolicy,
    pub(super) id: AiToolCallId,
    pub(super) provider_call_key: String,
    pub(super) argument_hash: String,
    pub(super) idempotency_key: Option<String>,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_fingerprint: String,
    pub(super) request: ToolGraphqlRequest,
    pub(super) generated_query: bool,
    pub(super) prepared_mutation: Option<AiPreparedGraphqlMutation>,
    pub(super) provenance: Option<AiToolExecutionProvenance>,
}

struct ResolvedUnapprovedTarget {
    descriptor: AiToolDescriptor,
    disclosure_fingerprint: String,
    request: ToolGraphqlRequest,
    generated_query: bool,
    prepared_mutation: Option<AiPreparedGraphqlMutation>,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn prepare_unapproved_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: &AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
    ) -> Result<PreparedUnapprovedCall, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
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

        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let idempotency_key = matches!(mode, UnapprovedToolMode::ReadOnly)
            .then(|| format!("ai-tool:{provider_call_key}"));
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id: id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: idempotency_key.clone(),
        };
        let ResolvedUnapprovedTarget {
            descriptor,
            disclosure_fingerprint,
            request,
            generated_query,
            prepared_mutation,
        } = match mode {
            UnapprovedToolMode::ReadOnly => {
                self.resolve_read_only_target(lease, provider_call, invocation)
                    .await?
            }
            UnapprovedToolMode::AutomaticMutation => {
                self.resolve_automatic_mutation_target(
                    lease,
                    id,
                    provider_call,
                    &context,
                    invocation,
                )
                .await?
            }
        };
        let provenance = if !generated_query && prepared_mutation.is_none() {
            Some(
                AiToolExecutionProvenance::from_provider_call(
                    lease,
                    provider_result,
                    provider_call.call_id(),
                    &descriptor,
                    &request,
                    session
                        .execution_selection
                        .as_deref()
                        .map(crate::AiSessionExecutionSelection::decode)
                        .transpose()?,
                )
                .map_err(|_| AiError::Conflict)?,
            )
        } else {
            None
        };
        let provenance = self
            .bind_original_provider_cursor(lease, provenance)
            .await?;
        self.runtime
            .preflight_tool_result_media(&descriptor, provider_result.provider_kind())?;

        Ok(PreparedUnapprovedCall {
            context,
            owner_principal_kind: session.owner_principal_kind,
            owner_subject: session.owner_subject,
            policy,
            id,
            provider_call_key,
            argument_hash,
            idempotency_key,
            descriptor,
            disclosure_fingerprint,
            request,
            generated_query,
            prepared_mutation,
            provenance,
        })
    }

    async fn resolve_read_only_target(
        &self,
        lease: &AiRunLease,
        provider_call: &AiProviderToolCall,
        invocation: GraphqlInvocationContext,
    ) -> Result<ResolvedUnapprovedTarget, AiError> {
        if let Some(descriptor) = self
            .runtime
            .tool_catalog()
            .descriptor(provider_call.tool_id())
            .cloned()
        {
            let disclosure_fingerprint = self
                .runtime
                .tool_catalog()
                .disclosure_schema(provider_call.tool_id())
                .map(|schema| schema.fingerprint.clone())
                .ok_or(AiError::Forbidden)?;
            if descriptor.fingerprint != provider_call.tool_fingerprint()
                || descriptor.operation_kind != AiToolOperationKind::Query
                || descriptor.operation_domain != AiToolOperationDomain::Application
                || descriptor.maturity != ToolMaturity::ReadOnly
                || descriptor.risk != AiToolRisk::ReadOnly
                || descriptor.approval != AiApprovalRule::None
                || !descriptor.idempotent
            {
                return Err(AiError::Forbidden);
            }
            let contract = descriptor
                .graphql_contract
                .clone()
                .ok_or(AiError::Forbidden)?;
            let request = ToolGraphqlRequest {
                document: descriptor.document.clone(),
                operation_name: contract.operation_name.clone(),
                contract,
                variables: provider_call.arguments().clone(),
                invocation,
            };
            self.runtime
                .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                .await?;
            Ok(ResolvedUnapprovedTarget {
                descriptor,
                disclosure_fingerprint,
                request,
                generated_query: false,
                prepared_mutation: None,
            })
        } else {
            let compiled = self.runtime.tool_catalog().compile_query_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
            )?;
            let (descriptor, disclosure, variables) = compiled.into_parts();
            let contract = descriptor
                .graphql_contract
                .clone()
                .ok_or(AiError::Forbidden)?;
            let request = ToolGraphqlRequest {
                document: descriptor.document.clone(),
                operation_name: contract.operation_name.clone(),
                contract,
                variables,
                invocation,
            };
            Ok(ResolvedUnapprovedTarget {
                descriptor,
                disclosure_fingerprint: disclosure.fingerprint.clone(),
                request,
                generated_query: true,
                prepared_mutation: None,
            })
        }
    }

    async fn resolve_automatic_mutation_target(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
        provider_call: &AiProviderToolCall,
        context: &AiApplicationToolCallContext,
        invocation: GraphqlInvocationContext,
    ) -> Result<ResolvedUnapprovedTarget, AiError> {
        if let Some(descriptor) = self
            .runtime
            .tool_catalog()
            .descriptor(provider_call.tool_id())
            .cloned()
        {
            if descriptor.fingerprint != provider_call.tool_fingerprint()
                || !crate::runtime::is_automatic_application_mutation(&descriptor)
            {
                return Err(AiError::Forbidden);
            }
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                provider_call.arguments().clone(),
                context,
                None,
            )?;
            let authorization = self
                .runtime
                .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                .await?;
            if authorization.approval_requirement() != AiApprovalRule::None {
                return Err(AiError::Forbidden);
            }
            let disclosure = self
                .runtime
                .tool_catalog()
                .disclosure_schema(&descriptor.id)
                .ok_or(AiError::Forbidden)?
                .fingerprint
                .clone();
            Ok(ResolvedUnapprovedTarget {
                descriptor,
                disclosure_fingerprint: disclosure,
                request,
                generated_query: false,
                prepared_mutation: None,
            })
        } else {
            let prepared = self.runtime.prepare_mutation_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
                invocation,
            )?;
            if prepared.execution_policy()
                != graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic
            {
                return Err(AiError::Forbidden);
            }
            self.runtime
                .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                .await?;
            let descriptor = prepared.descriptor().clone();
            let disclosure_fingerprint = descriptor
                .graphql_contract
                .as_ref()
                .ok_or(AiError::Forbidden)?
                .disclosure_schema_fingerprint
                .clone();
            let request = prepared.request().clone();
            Ok(ResolvedUnapprovedTarget {
                descriptor,
                disclosure_fingerprint,
                request,
                generated_query: false,
                prepared_mutation: Some(prepared),
            })
        }
    }
}
