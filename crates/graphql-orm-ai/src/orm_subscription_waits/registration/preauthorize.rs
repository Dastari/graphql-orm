use graphql_orm::graphql::errors::OrmPublicError;

use super::types::PreauthorizedWaitRegistration;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{map_source, valid_fingerprint};
use crate::orm_subscription_waits::types::AiSubscriptionWaitRegistrationContext;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiError, AiProviderCallResult, AiRunLease, AiRunState, AiSubscriptionWaiterId, AiToolCallId,
    AiToolOperationDomain, AiToolOperationKind, GraphqlInvocationContext, ToolGraphqlRequest,
    ToolMaturity,
};

impl OrmAiSubscriptionWaitService {
    pub(super) async fn preauthorize_wait_registration(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiSubscriptionWaitRegistrationContext,
    ) -> Result<PreauthorizedWaitRegistration, AiError> {
        if lease.state() != AiRunState::Running
            || provider_result.session_id() != lease.session_id()
            || provider_result.run_id() != lease.run_id()
            || provider_result.attempt_id() != lease.attempt_id()
            || provider_result.lease_generation() != lease.lease_generation()
            || provider_result.tool_calls().len() != 1
            || context.rules.rules().target_scope() != &context.scope
            || context.rule_usage.validate(&context.rules).is_err()
        {
            return Err(AiError::Conflict);
        }
        context.result_egress_route.validate()?;
        let provider_call = &provider_result.tool_calls()[0];
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if descriptor.operation_kind != AiToolOperationKind::Subscription
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.id != *provider_call.tool_id()
            || capability_fingerprint != provider_call.tool_fingerprint()
            || !valid_fingerprint(&plan_fingerprint)
            || maximum_events == 0
            || timeout_seconds == 0
        {
            return Err(AiError::Forbidden);
        }
        let resolved_source = self.sources.resolve_compiled(&descriptor)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let semantic = contract
            .semantic_operation()
            .cloned()
            .ok_or(AiError::Forbidden)?;
        let waiter_id = AiSubscriptionWaiterId::new();
        let tool_call_id = AiToolCallId::new();
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract: contract.clone(),
            variables: variables.clone(),
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: provider_result.budget_reservation_id().0.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(lease.principal_reference(), &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), lease.principal_reference())?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        self.authorize_session(
            preauthorization.principal(),
            &session,
            lease,
            &context.scope,
        )
        .await?;
        self.authorize_rules(
            preauthorization.principal(),
            &context.scope,
            context.rules.rules().fingerprint(),
            context.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let protection_policy = self
            .current_protection_policy(preauthorization.principal(), &context.scope)
            .await?;
        let position = resolved_source
            .source
            .capture_position(preauthorization.principal(), &request)
            .await
            .map_err(map_source)?;
        if !position.has_valid_fingerprint() {
            return Err(AiError::PersistenceFailed);
        }
        Ok(PreauthorizedWaitRegistration {
            waiter_id,
            tool_call_id,
            descriptor,
            disclosure_schema,
            variables,
            condition,
            timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
            resolved_source,
            contract,
            semantic,
            request,
            preauthorization,
            session,
            protection_policy,
            position,
        })
    }
}
