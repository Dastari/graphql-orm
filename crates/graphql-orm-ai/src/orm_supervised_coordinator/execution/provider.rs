//! Provider turn wait-reclaim, heartbeat-fenced dispatch, and typed failure handling.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::preflight::PreparedTurnExecution;
use crate::orm_supervised_coordinator::coordinator::{
    AiSupervisedAgentCoordinator, SupervisedTurnStep, UnstartedTurnRetry,
};
use crate::orm_supervised_coordinator::heartbeat::SupervisedProviderTurnFailure;
use crate::orm_supervised_coordinator::native::{NativeExecution, NativeState};
use crate::orm_supervised_coordinator::replan::UnstartedReplanOutcome;
use crate::orm_supervised_coordinator::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiProviderCallPlan, AiResolvedRuleSet,
    AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

type ReclaimedSession = (
    Arc<dyn crate::AiProviderSessionService>,
    crate::AiProviderSessionClaim,
);

pub(super) struct DispatchedProviderTurn {
    pub(super) lease: AiRunLease,
    pub(super) guard: AiAgentLoopGuard,
    pub(super) classified_bindings: AiProviderCallPlan,
    pub(super) native_execution: Option<Arc<NativeExecution>>,
    pub(super) result: crate::AiProviderCallResult,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) planned_rules: AiResolvedRuleSet,
    pub(super) rule_usage: AiRuleRunUsage,
}

pub(super) enum ProviderDispatchOutcome {
    Step(SupervisedTurnStep),
    Completed(Box<DispatchedProviderTurn>),
}

impl AiSupervisedAgentCoordinator {
    pub(super) async fn dispatch_provider_turn(
        &self,
        prepared: Box<PreparedTurnExecution>,
        allow_unstarted_retry: bool,
    ) -> Result<ProviderDispatchOutcome, AiError> {
        let PreparedTurnExecution {
            mut lease,
            guard,
            rule_usage,
            native_mode,
            provider_plan,
            provider_session,
            scope,
            correlation_id,
            route,
            planned_rules,
            uses_byok,
            capability_delivery,
            resumed_checkpoint,
        } = *prepared;
        let unstarted_replan = if native_mode && allow_unstarted_retry {
            capability_delivery
                .as_ref()
                .zip(provider_session.as_ref())
                .and_then(|(delivery, session)| {
                    crate::AiUnstartedStaticOfferingReplan::prepare(
                        &provider_plan,
                        delivery,
                        session,
                    )
                })
        } else {
            None
        };
        let classified_bindings = provider_plan.clone();
        let reclaimed = if resumed_checkpoint && provider_session.is_some() {
            let Some(service) = &self.provider_session_service else {
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_reclaim_service_unavailable",
                        None,
                    )
                })
                .await
                .map(SupervisedTurnStep::Finished)
                .map(ProviderDispatchOutcome::Step);
            };
            match service.reclaim_after_wait(&lease).await {
                Ok(claim) => Some((service.clone(), claim)),
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "provider_session_wait_reclaim_failed",
                            None,
                        )
                    })
                    .await
                    .map(SupervisedTurnStep::Finished)
                    .map(ProviderDispatchOutcome::Step);
                }
            }
        } else {
            None
        };
        let native_execution = if native_mode {
            let services = self
                .native_services
                .clone()
                .ok_or(AiError::RuntimeNotReady)?;
            if provider_session.is_none() {
                return Err(AiError::Conflict);
            }
            Some(Arc::new(NativeExecution {
                services,
                run_control: self.run_control.clone(),
                rules: self.rule_resolver.clone(),
                scope: scope.clone(),
                correlation: correlation_id.clone(),
                route: route.clone(),
                fingerprint: planned_rules.fingerprint().to_owned(),
                turn: guard.provider_turns(),
                maximum_calls: guard.remaining_tool_capacity(),
                plan: provider_plan.clone(),
                capability_delivery,
                state: Mutex::new(NativeState {
                    usage: rule_usage,
                    calls: 0,
                    pending: None,
                    failure_lease: None,
                }),
            }))
        } else {
            None
        };
        let provider_result = if let Some(session_plan) = provider_session {
            let Some(service) = &self.provider_session_service else {
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_service_unavailable",
                        None,
                    )
                })
                .await
                .map(SupervisedTurnStep::Finished)
                .map(ProviderDispatchOutcome::Step);
            };
            // Provider execution nests reset, cleanup and generated fenced writes.
            // Heap-pin its state so those frames do not accumulate with this step.
            crate::orm_support::heap_future(|| {
                self.execute_retained_provider_with_heartbeats(
                    &mut lease,
                    provider_plan,
                    session_plan,
                    service.clone(),
                    native_execution.clone().map(|execution| {
                        execution as Arc<dyn crate::AiProviderDynamicToolExecution>
                    }),
                )
            })
            .await
        } else {
            crate::orm_support::heap_future(|| {
                self.execute_provider_with_heartbeats(&mut lease, provider_plan)
            })
            .await
        };
        match provider_result {
            Ok(result) => {
                // Before any later check can fail the turn: the provider
                // already holds the response.
                crate::orm_support::heap_future(|| {
                    self.run_control
                        .record_retained_provider_response(&lease, &result)
                })
                .await?;
                Ok(ProviderDispatchOutcome::Completed(Box::new(
                    DispatchedProviderTurn {
                        lease,
                        guard,
                        classified_bindings,
                        native_execution,
                        result,
                        scope,
                        correlation_id,
                        route,
                        planned_rules,
                        rule_usage,
                    },
                )))
            }
            Err(failure) => {
                // The completed execution future owns no transport/effect. Release every
                // SDK clone before any unstarted replan offers mutable static
                // configuration to the host.
                drop(classified_bindings);
                drop(native_execution);
                self.handle_provider_turn_failure(
                    failure,
                    lease,
                    guard,
                    rule_usage,
                    uses_byok,
                    &route,
                    &planned_rules,
                    unstarted_replan,
                    reclaimed.as_ref(),
                )
                .await
                .map(ProviderDispatchOutcome::Step)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_provider_turn_failure(
        &self,
        failure: SupervisedProviderTurnFailure,
        lease: AiRunLease,
        guard: AiAgentLoopGuard,
        rule_usage: AiRuleRunUsage,
        uses_byok: bool,
        route: &AiToolResultEgressRoute,
        planned_rules: &AiResolvedRuleSet,
        unstarted_replan: Option<crate::AiUnstartedStaticOfferingReplan>,
        reclaimed: Option<&ReclaimedSession>,
    ) -> Result<SupervisedTurnStep, AiError> {
        match failure {
            SupervisedProviderTurnFailure::Provider => {
                if let Some((service, claim)) = reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                    .await?
                    .is_some()
                {
                    return Ok(SupervisedTurnStep::Finished(
                        AiSupervisedAgentRunOutcome::Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        },
                    ));
                }
                crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_uncertain",
                        None,
                    )
                })
                .await
                .map(SupervisedTurnStep::Finished)
            }
            SupervisedProviderTurnFailure::BudgetDenied => {
                if let Some(context) = unstarted_replan {
                    match crate::orm_support::heap_future(|| {
                        self.handle_unstarted_budget_denial_replan(
                            &lease,
                            &guard,
                            &context,
                            uses_byok,
                            route,
                            planned_rules,
                        )
                    })
                    .await?
                    {
                        UnstartedReplanOutcome::Finished(outcome) => {
                            return Ok(SupervisedTurnStep::Finished(outcome));
                        }
                        UnstartedReplanOutcome::Retry(next) => {
                            // The original checkpoint was already consumed; the replacement pass only
                            // prices/discloses the same continuation and never consumes or invokes it again.
                            return Ok(SupervisedTurnStep::Retry(Box::new(UnstartedTurnRetry {
                                lease,
                                guard,
                                plan: *next,
                                rule_usage,
                            })));
                        }
                        UnstartedReplanOutcome::NoReplacement => {}
                    }
                }
                if let Some((service, claim)) = reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // A pre-transport reservation denial is certain and local: it
                // consumed no provider turn and left no reservation held.
                crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_budget_denied")
                })
                .await
                .map(SupervisedTurnStep::Finished)
            }
            SupervisedProviderTurnFailure::PreTransportProvider => {
                if let Some((service, claim)) = reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // The adapter proved that no business turn crossed the
                // provider boundary. The reservation has already been
                // released and retained-session cleanup, when applicable,
                // has been durably fenced by the call executor.
                crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_pre_transport_failed")
                })
                .await
                .map(SupervisedTurnStep::Finished)
            }
            SupervisedProviderTurnFailure::StatelessNativeItemRejected => {
                if let Some((service, claim)) = reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_native_item_rejected")
                })
                .await
                .map(SupervisedTurnStep::Finished)
            }
            SupervisedProviderTurnFailure::LeaseLost(error) => Err(error),
        }
    }
}
