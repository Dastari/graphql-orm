//! Core `OrmAiApplicationToolCallService` definition, access/protection primitives, and classification.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_runs::PreparedToolCallStart;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApprovalRule, AiEgressDecisionAudit, AiError, AiProviderCallResult, AiRunLease, AiRuntime,
    AiScope, AiSessionAction, AiToolCallId, AiToolOperationDomain, AiToolOperationKind, AiToolRisk,
    ContentProtectionContext, GraphqlInvocationContext, OrmAiRunService, ToolMaturity,
};

use super::support::{
    build_tool_request, canonical_json_hash, protection_context, provider_call_key, risk_value,
    validate_provider_binding, validate_session_binding, validate_supervised_descriptor,
};
use super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallLimits, AiApplicationToolDisposition,
    AiToolResultEgressRoute,
};
#[cfg(test)]
use super::types::{AutomaticMutationTestFault, UnapprovedToolMode};

/// Executes exact registered application queries through current auth and the
/// ordinary GraphQL resolver path, then protects and fences their results.
#[derive(Clone)]
pub struct OrmAiApplicationToolCallService {
    pub(super) run_service: OrmAiRunService,
    pub(super) runtime: Arc<AiRuntime>,
    pub(super) egress_audit: Arc<dyn AiEgressDecisionAudit>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiApplicationToolCallLimits,
    #[cfg(test)]
    pub(super) automatic_mutation_fault: Option<AutomaticMutationTestFault>,
}

impl OrmAiApplicationToolCallService {
    pub(crate) fn runtime(&self) -> &AiRuntime {
        &self.runtime
    }

    pub(crate) fn run_service(&self) -> &OrmAiRunService {
        &self.run_service
    }

    pub(crate) fn egress_audit(&self) -> &dyn AiEgressDecisionAudit {
        self.egress_audit.as_ref()
    }

    pub(crate) async fn prepare_native_blocked_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
    ) -> Result<(PreparedToolCallStart, crate::AiContentProtectionPolicy), AiError> {
        if self
            .classify_tool_call(lease, provider_result, &context)
            .await?
            == AiApplicationToolDisposition::ReadOnly
        {
            return Err(AiError::Forbidden);
        }
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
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
        let (descriptor, request, is_static) = if let Some(descriptor) = self
            .runtime
            .tool_catalog()
            .descriptor(provider_call.tool_id())
            .cloned()
        {
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                provider_call.arguments().clone(),
                &context,
                None,
            )?;
            (descriptor, request, true)
        } else {
            let prepared = self.runtime.prepare_mutation_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
                GraphqlInvocationContext {
                    run_id: lease.run_id(),
                    tool_call_id: id,
                    scope: context.scope.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    idempotency_key: None,
                },
            )?;
            (
                prepared.descriptor().clone(),
                prepared.request().clone(),
                false,
            )
        };
        let execution_provenance = if is_static {
            Some(
                crate::AiToolExecutionProvenance::from_provider_call(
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
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        Ok((
            PreparedToolCallStart {
                id: id.0,
                provider_call_key: provider_call_key(lease, provider_call.call_id()),
                provider_call_id: provider_call.call_id().to_owned(),
                provider_kind: provider_result.provider_kind().as_str().to_owned(),
                provider_model: provider_result.provider_model().to_owned(),
                provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                budget_reservation_id: provider_result.budget_reservation_id().0,
                provider_turn_index: i64::from(context.provider_turn_index),
                tool_call_index: i64::try_from(context.tool_call_index)
                    .map_err(|_| AiError::Conflict)?,
                tool_id: descriptor.id.as_str().to_owned(),
                tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                execution_provenance,
                native_preflight_refusal: None,
                protected_arguments,
                argument_hash: canonical_json_hash(provider_call.arguments())?,
                risk: risk_value(descriptor.risk).to_owned(),
                idempotency_key: None,
                correlation_id: context.correlation_id,
                causation_id: context.causation_id,
                delegation_reference: context.delegation_reference,
                started_event: None,
                expected_owner_principal_kind: session.owner_principal_kind,
                expected_owner_subject: session.owner_subject,
                expected_scope_kind: context.scope.kind,
                expected_scope_id: context.scope.id,
                expected_tenant_id: context.scope.tenant_id,
            },
            policy,
        ))
    }

    /// Classifies one validated registered application call under current policy.
    ///
    /// # Errors
    ///
    /// Fails closed for stale provider/session bindings, invalid arguments,
    /// unsupported descriptors, or current access/policy denial. Generated
    /// capabilities are compiled through their existing closed typed paths.
    pub async fn classify_tool_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
    ) -> Result<AiApplicationToolDisposition, AiError> {
        validate_provider_binding(self, lease, provider_result, context)?;
        let call = &provider_result.tool_calls()[context.tool_call_index];
        if serde_json::to_vec(call.arguments())
            .map_err(|_| AiError::Forbidden)?
            .len()
            > self.limits.maximum_argument_bytes
        {
            return Err(AiError::Forbidden);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        self.current_access(lease, &context.scope).await?;
        let Some(descriptor) = self.runtime.tool_catalog().descriptor(call.tool_id()) else {
            let invocation = GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id: AiToolCallId::new(),
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: context.causation_id.clone(),
                delegation_reference: context.delegation_reference.clone(),
                idempotency_key: None,
            };
            if self
                .runtime
                .tool_catalog()
                .mutation_capability(call.tool_id())
                .is_some()
            {
                let prepared = self.runtime.prepare_mutation_capability(
                    call.tool_id(),
                    call.tool_fingerprint(),
                    call.arguments().clone(),
                    invocation,
                )?;
                let authorization = self
                    .runtime
                    .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                    .await?;
                return match (
                    prepared.execution_policy(),
                    authorization.approval_requirement(),
                ) {
                    (
                        graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic,
                        AiApprovalRule::None,
                    ) => Ok(AiApplicationToolDisposition::AutomaticMutation),
                    (
                        graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired,
                        AiApprovalRule::OneShot,
                    ) => Ok(AiApplicationToolDisposition::ApprovalRequired),
                    _ => Err(AiError::Forbidden),
                };
            }
            self.runtime
                .preauthorize_query_capability(
                    lease.principal_reference(),
                    call.tool_id(),
                    call.tool_fingerprint(),
                    call.arguments().clone(),
                    invocation,
                )
                .await?;
            return Ok(AiApplicationToolDisposition::ReadOnly);
        };
        if descriptor.fingerprint != call.tool_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let request = build_tool_request(
            lease,
            AiToolCallId::new(),
            descriptor,
            call.arguments().clone(),
            context,
            None,
        )?;
        let authorization = self
            .runtime
            .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
            .await?;
        if descriptor.operation_kind == AiToolOperationKind::Query
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::ReadOnly
            && descriptor.risk == AiToolRisk::ReadOnly
            && descriptor.idempotent
            && authorization.approval_requirement() == AiApprovalRule::None
        {
            return Ok(AiApplicationToolDisposition::ReadOnly);
        }
        if crate::runtime::is_automatic_application_mutation(descriptor) {
            return match authorization.approval_requirement() {
                AiApprovalRule::None => Ok(AiApplicationToolDisposition::AutomaticMutation),
                AiApprovalRule::OneShot => Ok(AiApplicationToolDisposition::ApprovalRequired),
                _ => Err(AiError::Forbidden),
            };
        }
        validate_supervised_descriptor(descriptor, call.tool_fingerprint())?;
        if authorization.approval_requirement() == AiApprovalRule::OneShot {
            Ok(AiApplicationToolDisposition::ApprovalRequired)
        } else {
            Err(AiError::Forbidden)
        }
    }

    /// Creates a protected ORM-backed application-tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            run_service,
            runtime,
            egress_audit,
            clock,
            limits,
            #[cfg(test)]
            automatic_mutation_fault: None,
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_automatic_mutation_fault(
        mut self,
        fault: AutomaticMutationTestFault,
    ) -> Self {
        self.automatic_mutation_fault = Some(fault);
        self
    }

    #[cfg(test)]
    pub(super) fn inject_automatic_mutation_fault(
        &self,
        mode: UnapprovedToolMode,
        fault: AutomaticMutationTestFault,
    ) -> Result<(), AiError> {
        if matches!(mode, UnapprovedToolMode::AutomaticMutation)
            && self.automatic_mutation_fault == Some(fault)
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(())
    }

    pub(super) fn validate_outer_binding(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
        route: &AiToolResultEgressRoute,
    ) -> Result<(), AiError> {
        route.validate()?;
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), lease)
            || result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || (result.provider_response_id().is_none() && !result.uses_stateless_continuation())
            || context.provider_turn_index >= self.limits.maximum_provider_turns
            || context.tool_call_index >= self.limits.maximum_calls_per_turn
            || context.tool_call_index >= result.tool_calls().len()
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }

    pub(crate) async fn current_access(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        let now = self.clock.now();
        if principal.resolved_at() > now
            || now - principal.resolved_at() > self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .runtime
            .access_policy()
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(principal)
    }

    pub(crate) async fn protect(
        &self,
        policy: &crate::AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .runtime
            .content_protector()
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    pub(crate) async fn open(
        &self,
        policy: &crate::AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: crate::ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.runtime
            .content_protector()
            .open(policy, &context, &envelope)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })
    }
}
