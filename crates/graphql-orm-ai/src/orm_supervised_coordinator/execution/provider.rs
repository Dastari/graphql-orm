//! Provider-turn execution, failure classification handling, and bounded
//! unstarted static-offering replanning for the supervised coordinator.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::super::completion::SupervisedProviderTurnFailure;
use super::super::coordinator::AiSupervisedAgentCoordinator;
use super::super::native;
use super::super::types::AiSupervisedAgentRunOutcome;
use super::preflight::PreparedTurn;
use super::runner::UnstartedTurnRetry;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiProviderCallPlan, AiResolvedRuleSet,
    AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

pub(super) struct ExecutedProviderTurn {
    pub(super) lease: AiRunLease,
    pub(super) guard: AiAgentLoopGuard,
    pub(super) result: crate::AiProviderCallResult,
    pub(super) classified_bindings: AiProviderCallPlan,
    pub(super) native_execution: Option<Arc<native::NativeExecution>>,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) planned_rules: AiResolvedRuleSet,
    pub(super) rule_usage: AiRuleRunUsage,
}

pub(super) enum ProviderPhaseOutcome {
    Completed(Box<ExecutedProviderTurn>),
    Finished(AiSupervisedAgentRunOutcome),
    Retry(Box<UnstartedTurnRetry>),
}

impl AiSupervisedAgentCoordinator {
    pub(super) async fn execute_provider_phase(
        &self,
        prepared: PreparedTurn,
    ) -> Result<ProviderPhaseOutcome, AiError> {
        let PreparedTurn {
            mut lease,
            guard,
            native_mode,
            provider_plan,
            classified_bindings,
            provider_session,
            scope,
            correlation_id,
            route,
            planned_rules,
            uses_byok,
            capability_delivery,
            rule_usage,
            unstarted_replan,
            reclaimed,
        } = prepared;
        let native_execution = if native_mode {
            let services = self
                .native_services
                .clone()
                .ok_or(AiError::RuntimeNotReady)?;
            if provider_session.is_none() {
                return Err(AiError::Conflict);
            }
            Some(Arc::new(native::NativeExecution {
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
                state: Mutex::new(native::NativeState {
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
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_service_unavailable",
                        None,
                    )
                })
                .await)
                    .map(ProviderPhaseOutcome::Finished);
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
        let result = match provider_result {
            Ok(result) => {
                // Before any later check can fail the turn: the provider
                // already holds the response.
                crate::orm_support::heap_future(|| {
                    self.run_control
                        .record_retained_provider_response(&lease, &result)
                })
                .await?;
                result
            }
            Err(SupervisedProviderTurnFailure::Provider) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                    .await?
                    .is_some()
                {
                    return Ok(ProviderPhaseOutcome::Finished(
                        AiSupervisedAgentRunOutcome::Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        },
                    ));
                }
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_uncertain",
                        None,
                    )
                })
                .await)
                    .map(ProviderPhaseOutcome::Finished);
            }
            Err(SupervisedProviderTurnFailure::BudgetDenied) => {
                if let Some(context) = unstarted_replan {
                    // The completed execution future owns no transport/effect. Release every
                    // SDK clone before offering mutable static configuration to the host.
                    drop(classified_bindings);
                    drop(native_execution);
                    if context.ready_for_callback().is_err() {
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderTurn,
                                "unstarted_static_offering_plan_still_frozen",
                                None,
                            )
                        })
                        .await)
                            .map(ProviderPhaseOutcome::Finished);
                    }
                    if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                        .await?
                        .is_some()
                    {
                        return Ok(ProviderPhaseOutcome::Finished(
                            AiSupervisedAgentRunOutcome::Cancelled {
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            },
                        ));
                    }
                    let cleanup_is_current = if let Some(service) = &self.provider_session_service {
                        let now = self.clock.now();
                        crate::orm_support::heap_future(|| {
                            context.validate_unstarted_cleanup(&lease, service.as_ref(), now)
                        })
                        .await
                        .is_ok()
                    } else {
                        false
                    };
                    if !cleanup_is_current {
                        return (crate::orm_support::heap_future(|| {
                            self.finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderTurn,
                                "unstarted_static_offering_cleanup_not_proved",
                                None,
                            )
                        })
                        .await)
                            .map(ProviderPhaseOutcome::Finished);
                    }
                    let replacement = crate::orm_support::heap_future(|| {
                        self.replan_unstarted_static_offering_bounded(
                            &lease,
                            guard.provider_turns(),
                            &context,
                        )
                    })
                    .await;
                    if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                        .await?
                        .is_some()
                    {
                        return Ok(ProviderPhaseOutcome::Finished(
                            AiSupervisedAgentRunOutcome::Cancelled {
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            },
                        ));
                    }
                    let replacement = match replacement {
                        Ok(replacement) => replacement,
                        Err(_) => {
                            return (crate::orm_support::heap_future(|| {
                                self.finish_failed(
                                    &lease,
                                    &guard,
                                    "unstarted_static_offering_replan_refused",
                                )
                            })
                            .await)
                                .map(ProviderPhaseOutcome::Finished);
                        }
                    };
                    if let Some(next) = replacement {
                        if !next.native
                            || next.uses_byok != uses_byok
                            || next.result_egress_route != route
                            || next.rules.fingerprint() != planned_rules.fingerprint()
                            || next
                                .capability_delivery
                                .as_ref()
                                .zip(next.provider_session.as_ref())
                                .is_none_or(|(delivery, session)| {
                                    context
                                        .validate_replacement(
                                            &next.provider_call,
                                            delivery,
                                            session,
                                        )
                                        .is_err()
                                })
                        {
                            return (crate::orm_support::heap_future(|| {
                                self.finish_failed(
                                    &lease,
                                    &guard,
                                    "unstarted_static_offering_replan_invalid",
                                )
                            })
                            .await)
                                .map(ProviderPhaseOutcome::Finished);
                        }
                        // The original checkpoint was already consumed; the replacement pass only
                        // prices/discloses the same continuation and never consumes or invokes it again.
                        return Ok(ProviderPhaseOutcome::Retry(Box::new(UnstartedTurnRetry {
                            lease,
                            guard,
                            plan: next,
                            rule_usage,
                        })));
                    }
                }
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // A pre-transport reservation denial is certain and local: it
                // consumed no provider turn and left no reservation held.
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_budget_denied")
                })
                .await)
                    .map(ProviderPhaseOutcome::Finished);
            }
            Err(SupervisedProviderTurnFailure::PreTransportProvider) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // The adapter proved that no business turn crossed the
                // provider boundary. The reservation has already been
                // released and retained-session cleanup, when applicable,
                // has been durably fenced by the call executor.
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_pre_transport_failed")
                })
                .await)
                    .map(ProviderPhaseOutcome::Finished);
            }
            Err(SupervisedProviderTurnFailure::StatelessNativeItemRejected) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_native_item_rejected")
                })
                .await)
                    .map(ProviderPhaseOutcome::Finished);
            }
            Err(SupervisedProviderTurnFailure::LeaseLost(error)) => return Err(error),
        };
        Ok(ProviderPhaseOutcome::Completed(Box::new(
            ExecutedProviderTurn {
                lease,
                guard,
                result,
                classified_bindings,
                native_execution,
                scope,
                correlation_id,
                route,
                planned_rules,
                rule_usage,
            },
        )))
    }
}
