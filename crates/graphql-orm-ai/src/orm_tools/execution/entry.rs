//! Entry points, orchestration, and automatic-mutation recovery for unapproved tool execution.

use crate::{AiError, AiProviderCallResult, AiRunCompletion, AiRunLease, AiRunState, AiToolCallId};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::types::{
    AiApplicationToolCallContext, AiConsequentialToolCallOutcome, AiPersistedApplicationToolCall,
    AiToolResultEgressRoute, UnapprovedToolMode,
};
use super::dispatch::DispatchUnapprovedCall;
use super::start::StartUnapprovedCall;

impl OrmAiApplicationToolCallService {
    /// Executes one exact provider-requested, explicitly enabled read query.
    ///
    /// The provider call must originate from a successful exactly bound turn.
    /// Arguments are protected and persisted before execution. The service
    /// rehydrates and checks access, invokes [`AiRuntime::execute_tool`](crate::AiRuntime::execute_tool) (which
    /// rehydrates again and uses ordinary resolver authorization), rechecks
    /// access, obtains and audits an exact tool-result egress decision, and
    /// atomically protects/fences the final row, step, event, and renewed run.
    /// Consequential, proposal, mutation, subscription, approval-required, and
    /// non-idempotent descriptors fail closed.
    ///
    /// # Errors
    ///
    /// Returns an error for stale result/lease/context binding, current access
    /// denial, a changed descriptor, malformed/oversized arguments or result,
    /// unavailable protection, a stale fence, or persistence failure. Resolver
    /// and egress/audit denials are returned as durable non-panicking outcomes.
    pub async fn execute_read_only(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let fallback_context = context.clone();
        let fallback_route = route.clone();
        match Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::ReadOnly,
        ))
        .await
        {
            Ok(AiConsequentialToolCallOutcome::Persisted(call)) => Ok(*call),
            Ok(AiConsequentialToolCallOutcome::RecoveryRequired { .. }) => Err(AiError::Conflict),
            Err(error) => {
                let Some(code) = crate::classify_safe_application_tool_error(&error) else {
                    return Err(error);
                };
                self.persist_safe_read_failure(
                    lease,
                    provider_result,
                    fallback_context,
                    fallback_route,
                    code,
                )
                .await
            }
        }
    }

    /// Executes one exact generated mutation classified `Automatic`.
    ///
    /// The service compiles and freshly preauthorizes the closed plan, then
    /// atomically persists the exact capability/plan/fence before invoking the
    /// resolver. Any timeout or uncertain post-checkpoint execution closes the
    /// run as `RecoveryRequired`; automatic mutations are never replayed.
    ///
    /// # Errors
    ///
    /// Returns a safe error before the pre-effect checkpoint for invalid
    /// bindings or authority denial. After that boundary, execution ambiguity
    /// is returned as a durable recovery-required outcome.
    pub async fn execute_automatic_mutation(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::AutomaticMutation,
        ))
        .await
    }

    // Construct the owning effect future in a short-lived frame that returns before polling.
    // Boxing inside an async poll keeps large construction temporaries on the nested stack.
    #[inline(never)]
    fn boxed_unapproved<'a>(
        &'a self,
        lease: &'a AiRunLease,
        provider_result: &'a AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
    ) -> futures::future::BoxFuture<'a, Result<AiConsequentialToolCallOutcome, AiError>> {
        Box::pin(self.execute_unapproved(lease, provider_result, context, route, mode))
    }

    async fn execute_unapproved(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        let prepared = self
            .prepare_unapproved_call(lease, provider_result, context, &route, mode)
            .await?;
        let provider_call = provider_result
            .tool_calls()
            .get(prepared.context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let active_lease = match self
            .begin_unapproved_call(lease, provider_result, provider_call, &prepared, mode)
            .await?
        {
            StartUnapprovedCall::Active(active_lease) => active_lease,
            StartUnapprovedCall::Recovered(outcome) => return Ok(outcome),
        };
        let (renewed_lease, dispatched) = match self
            .dispatch_unapproved_call(
                &active_lease,
                provider_result,
                provider_call,
                prepared,
                mode,
            )
            .await?
        {
            DispatchUnapprovedCall::Executed { lease, dispatched } => (lease, dispatched),
            DispatchUnapprovedCall::Recovered(outcome) => return Ok(outcome),
        };
        let id = dispatched.id;
        let finalization = Box::pin(self.finalize_unapproved_call(
            &renewed_lease,
            provider_result,
            provider_call,
            dispatched,
            route,
            mode,
        ))
        .await;
        match finalization {
            Ok(outcome) => Ok(outcome),
            Err(error) if matches!(mode, UnapprovedToolMode::AutomaticMutation) => {
                match self
                    .mark_automatic_recovery(
                        &renewed_lease,
                        id,
                        provider_result.provider_response_id().map(str::to_owned),
                    )
                    .await
                {
                    Ok(outcome) => Ok(outcome),
                    Err(_) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn mark_automatic_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "automatic_mutation_uncertain",
                    Some("automatic_mutation_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }
}
