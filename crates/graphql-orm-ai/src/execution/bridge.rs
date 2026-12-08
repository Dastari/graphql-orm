use std::sync::Arc;

use agql_auth::{CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};

use crate::{
    AiApprovalRule, AiToolAuthorizationDecision, AiToolAuthorizationPolicy, AiToolDescriptor,
    AiToolId, ToolExecutionError,
};

use super::{
    AiRegisteredToolExecutionBinding, AuthenticatedGraphqlExecutor, GraphqlExecutionTargetRegistry,
    GraphqlRequestContextFactory, ToolGraphqlRequest, ToolGraphqlResponse,
};

/// Security-preserving bridge that always rehydrates before constructing and
/// executing a tool request.
#[derive(Clone)]
pub struct AuthenticatedToolBridge {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    authorization_policy: Arc<dyn AiToolAuthorizationPolicy>,
    context_factory: Arc<dyn GraphqlRequestContextFactory>,
    executor: Arc<dyn AuthenticatedGraphqlExecutor>,
    targets: GraphqlExecutionTargetRegistry,
}

impl AuthenticatedToolBridge {
    /// Creates a bridge from host implementations.
    pub fn new(
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        authorization_policy: Arc<dyn AiToolAuthorizationPolicy>,
        context_factory: Arc<dyn GraphqlRequestContextFactory>,
        executor: Arc<dyn AuthenticatedGraphqlExecutor>,
        targets: GraphqlExecutionTargetRegistry,
    ) -> Self {
        Self {
            principal_resolver: principal_resolver.into(),
            authorization_policy,
            context_factory,
            executor,
            targets,
        }
    }

    /// Rehydrates the principal, builds the canonical request envelope, and
    /// executes the static request.
    pub async fn execute(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)?;
        self.execute_with_binding(principal_reference, descriptor, request, binding)
            .await
    }

    pub(crate) async fn execute_generated_query(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::generated_query(
            capability_id,
            capability_fingerprint,
            descriptor,
            &request,
        )?;
        self.execute_with_binding(principal_reference, descriptor, request, binding)
            .await
    }

    pub(crate) async fn execute_generated_mutation(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::generated_mutation(
            capability_id,
            capability_fingerprint,
            descriptor,
            &request,
        )?;
        self.execute_with_binding_and_effect_guard(
            principal_reference,
            descriptor,
            request,
            binding,
            effect_guard,
        )
        .await
    }

    pub(crate) async fn execute_with_binding(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        self.execute_with_binding_and_effect_guard(
            principal_reference,
            descriptor,
            request,
            binding,
            None,
        )
        .await
    }

    async fn execute_with_binding_and_effect_guard(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        if !binding.matches_request(&request) {
            return Err(ToolExecutionError::StaleContract);
        }
        let admission = async {
            let target = self
                .targets
                .validate_contract(&request.contract, &request.document)?;
            let principal = crate::principal_projection::resolve_current_reference(
                self.principal_resolver.as_ref(),
                principal_reference,
            )
            .await
            .map_err(|_| ToolExecutionError::Reauthorization)?;
            let authorization = self
                .authorization_policy
                .authorize_request(&principal, descriptor, &request)
                .await;
            if !authorization.is_complete_allow()
                || authorization.approval_requirement() != AiApprovalRule::None
            {
                if authorization.authentication_required() {
                    return Err(ToolExecutionError::Reauthorization);
                }
                return Err(ToolExecutionError::Authorization);
            }
            let admitted = binding.clone().with_current_authorization(&authorization);
            Ok((principal, target, admitted, authorization))
        }
        .await
        .map_err(|error| {
            crate::execution_rejection::before_executor_error(&binding, &request, error)
        })?;
        let (principal, target, binding, authorization) = admission;
        let context = self
            .context_factory
            .build_registered(&principal, target, &binding, &request)
            .await
            .map_err(|error| {
                crate::execution_rejection::before_executor_error(&binding, &request, error)
            })?;
        let expected_request = request.clone();
        let response = match &effect_guard {
            Some(guard) => {
                self.executor
                    .execute_registered_with_effect_guard(context, &binding, request, guard.clone())
                    .await
            }
            None => {
                self.executor
                    .execute_registered(context, &binding, request)
                    .await
            }
        }
        .map_err(|error| match error {
            ToolExecutionError::RejectedBeforeExecution(proof) => {
                crate::execution_rejection::validate_rejection(&binding, &expected_request, proof)
            }
            error => error,
        })?;
        if effect_guard
            .as_ref()
            .is_some_and(|guard| !guard.was_committed())
        {
            return Err(ToolExecutionError::Authorization);
        }
        Ok((response, authorization))
    }

    /// Rehydrates and authorizes an exact registered request without invoking
    /// its resolver.
    ///
    /// This is only a current host tool-policy decision. It does not prove
    /// resolver authorization, unchanged application resources, approval, or
    /// successful execution.
    pub(crate) async fn preauthorize(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<(ResolvedPrincipal, AiToolAuthorizationDecision), ToolExecutionError> {
        if request.operation_name != request.contract.operation_name {
            return Err(ToolExecutionError::StaleContract);
        }
        self.targets
            .validate_contract(&request.contract, &request.document)?;
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            principal_reference,
        )
        .await
        .map_err(|_| ToolExecutionError::Reauthorization)?;
        let authorization = self
            .authorization_policy
            .authorize_request(&principal, descriptor, request)
            .await;
        if !authorization.is_complete_allow() {
            if authorization.authentication_required() {
                return Err(ToolExecutionError::Reauthorization);
            }
            return Err(ToolExecutionError::Authorization);
        }
        Ok((principal, authorization))
    }

    /// Executes only when a newly recomputed host policy decision still
    /// matches the policy version and safe authorization-state digest bound to
    /// a consumed one-shot approval.
    #[cfg(test)]
    pub(crate) async fn execute_bound(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        expected_policy_version: &str,
        expected_authorization_state_digest: &str,
        required_approval: Option<AiApprovalRule>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)?;
        self.execute_registered_bound_requiring(
            principal_reference,
            descriptor,
            request,
            binding,
            expected_policy_version,
            expected_authorization_state_digest,
            required_approval,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_registered_bound(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
        expected_policy_version: &str,
        expected_authorization_state_digest: &str,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        self.execute_registered_bound_requiring(
            principal_reference,
            descriptor,
            request,
            binding,
            expected_policy_version,
            expected_authorization_state_digest,
            None,
            effect_guard,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_registered_bound_requiring(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
        expected_policy_version: &str,
        expected_authorization_state_digest: &str,
        required_approval: Option<AiApprovalRule>,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        if !binding.matches_request(&request) {
            return Err(ToolExecutionError::StaleContract);
        }
        let admission = async {
            let (principal, authorization) = self
                .preauthorize(principal_reference, descriptor, &request)
                .await?;
            if authorization.policy_version != expected_policy_version
                || authorization.authorization_state_digest != expected_authorization_state_digest
                || required_approval
                    .is_some_and(|required| authorization.approval_requirement() != required)
            {
                return Err(ToolExecutionError::Authorization);
            }
            let target = self
                .targets
                .validate_contract(&request.contract, &request.document)?;
            let admitted = binding.clone().with_current_authorization(&authorization);
            Ok((principal, target, admitted, authorization))
        }
        .await
        .map_err(|error| {
            crate::execution_rejection::before_executor_error(&binding, &request, error)
        })?;
        let (principal, target, binding, authorization) = admission;
        let context = self
            .context_factory
            .build_registered(&principal, target, &binding, &request)
            .await
            .map_err(|error| {
                crate::execution_rejection::before_executor_error(&binding, &request, error)
            })?;
        let expected_request = request.clone();
        let response = match &effect_guard {
            Some(guard) => {
                self.executor
                    .execute_registered_with_effect_guard(context, &binding, request, guard.clone())
                    .await
            }
            None => {
                self.executor
                    .execute_registered(context, &binding, request)
                    .await
            }
        }
        .map_err(|error| match error {
            ToolExecutionError::RejectedBeforeExecution(proof) => {
                crate::execution_rejection::validate_rejection(&binding, &expected_request, proof)
            }
            error => error,
        })?;
        if effect_guard
            .as_ref()
            .is_some_and(|guard| !guard.was_committed())
        {
            return Err(ToolExecutionError::Authorization);
        }
        Ok((response, authorization))
    }
}
