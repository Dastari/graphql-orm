//! Pre-provider turn fencing: rule validation, checkpoint consumption,
//! post-consume revalidation, provider-session wait reclaim, and final
//! subscription admission.

use std::sync::Arc;

use super::super::coordinator::AiSupervisedAgentCoordinator;
use super::super::plan::AiSupervisedAgentTurnPlan;
use super::super::types::AiSupervisedAgentRunOutcome;
use crate::run_state::is_operational_failure;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentLoopGuard,
    AiAgentRecoveryPhase, AiError, AiProviderCallPlan, AiResolvedRuleSet, AiRuleRunUsage,
    AiRunLease, AiScope, AiToolResultEgressRoute,
};

pub(super) type ReclaimedSession = (
    Arc<dyn crate::AiProviderSessionService>,
    crate::AiProviderSessionClaim,
);

pub(super) struct PreparedTurn {
    pub(super) lease: AiRunLease,
    pub(super) guard: AiAgentLoopGuard,
    pub(super) native_mode: bool,
    pub(super) provider_plan: AiProviderCallPlan,
    pub(super) classified_bindings: AiProviderCallPlan,
    pub(super) provider_session: Option<crate::AiProviderSessionTurnPlan>,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) planned_rules: AiResolvedRuleSet,
    pub(super) uses_byok: bool,
    pub(super) capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) unstarted_replan: Option<crate::AiUnstartedStaticOfferingReplan>,
    pub(super) reclaimed: Option<ReclaimedSession>,
}

pub(super) enum PreflightOutcome {
    Ready(Box<PreparedTurn>),
    Finished(AiSupervisedAgentRunOutcome),
}

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare_turn_preflight(
        &self,
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        mut rule_usage: AiRuleRunUsage,
        adopted: Option<&AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
        allow_unstarted_retry: bool,
    ) -> Result<PreflightOutcome, AiError> {
        if !guard.can_begin_provider_turn() {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_provider_turn_limit_reached")
            })
            .await)
                .map(PreflightOutcome::Finished);
        }
        let native_mode = plan.native;
        let (
            mut provider_plan,
            provider_session,
            scope,
            correlation_id,
            route,
            planned_rules,
            uses_byok,
            capability_delivery,
        ) = plan.into_parts();
        let resolution = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(&lease, &scope)
        })
        .await
        {
            Ok(resolution) if resolution.rules().fingerprint() == planned_rules.fingerprint() => {
                resolution
            }
            // The checkpoint is still linked here.
            Err(error)
                if (adopted.is_some()
                    || adopted_automatic.is_some()
                    || adopted_subscription.is_some())
                    && is_operational_failure(&error) =>
            {
                return (crate::orm_support::heap_future(|| {
                    self.leave_to_next_attempt(
                        &lease,
                        "supervised_rule_plan_stale",
                        error,
                        guard.provider_turns(),
                        guard.total_tool_calls(),
                    )
                })
                .await)
                    .map(PreflightOutcome::Finished);
            }
            _ => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_plan_stale")
                })
                .await)
                    .map(PreflightOutcome::Finished);
            }
        };
        let started_usage = match rule_usage.validate(&resolution) {
            Ok(usage) => usage,
            Err(_) => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_duration_exceeded")
                })
                .await)
                    .map(PreflightOutcome::Finished);
            }
        };
        if (if native_mode {
            provider_plan.project_classified_rule_usage(&resolution, started_usage, uses_byok)
        } else {
            provider_plan.project_supervised_rule_usage(&resolution, started_usage, uses_byok)
        })
        .is_err()
        {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_rule_plan_denied")
            })
            .await)
                .map(PreflightOutcome::Finished);
        }
        rule_usage = started_usage;
        if let Some(adopted) = adopted {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control.consume(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(error) if is_operational_failure(&error) => {
                    return (crate::orm_support::heap_future(|| {
                        self.leave_to_next_attempt(
                            &lease,
                            "supervised_checkpoint_consumption_failed",
                            error,
                            guard.provider_turns(),
                            guard.total_tool_calls(),
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "supervised_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
            };
            if let Some(outcome) = self
                .revalidate_rules_after_consume(
                    &lease,
                    &guard,
                    &scope,
                    &planned_rules,
                    rule_usage,
                    native_mode,
                    uses_byok,
                    &mut provider_plan,
                    "supervised_rule_changed_after_consume",
                    "supervised_rule_denied_after_consume",
                )
                .await?
            {
                return Ok(PreflightOutcome::Finished(outcome));
            }
        } else if let Some(adopted) = adopted_automatic {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control.consume_automatic(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(error) if is_operational_failure(&error) => {
                    return (crate::orm_support::heap_future(|| {
                        self.leave_to_next_attempt(
                            &lease,
                            "automatic_checkpoint_consumption_failed",
                            error,
                            guard.provider_turns(),
                            guard.total_tool_calls(),
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "automatic_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
            };
            if let Some(outcome) = self
                .revalidate_rules_after_consume(
                    &lease,
                    &guard,
                    &scope,
                    &planned_rules,
                    rule_usage,
                    native_mode,
                    uses_byok,
                    &mut provider_plan,
                    "automatic_rule_changed_after_consume",
                    "automatic_rule_denied_after_consume",
                )
                .await?
            {
                return Ok(PreflightOutcome::Finished(outcome));
            }
        } else if let Some(adopted) = adopted_subscription {
            let consumed = crate::orm_support::heap_future(|| {
                self.checkpoint_control
                    .consume_subscription(&lease, adopted)
            })
            .await;
            lease = match consumed {
                Ok(renewed) => renewed,
                Err(error) if is_operational_failure(&error) => {
                    return (crate::orm_support::heap_future(|| {
                        self.leave_to_next_attempt(
                            &lease,
                            "subscription_checkpoint_consumption_failed",
                            error,
                            guard.provider_turns(),
                            guard.total_tool_calls(),
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            crate::orm_coordinator::adoption_failure_code(
                                &consumed,
                                "subscription_checkpoint_consumption_failed",
                            ),
                            None,
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
            };
            if let Some(outcome) = self
                .revalidate_rules_after_consume(
                    &lease,
                    &guard,
                    &scope,
                    &planned_rules,
                    rule_usage,
                    native_mode,
                    uses_byok,
                    &mut provider_plan,
                    "subscription_rule_changed_after_consume",
                    "subscription_rule_denied_after_consume",
                )
                .await?
            {
                return Ok(PreflightOutcome::Finished(outcome));
            }
        }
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
        let resumed_checkpoint =
            adopted.is_some() || adopted_automatic.is_some() || adopted_subscription.is_some();
        let reclaimed = if resumed_checkpoint && provider_session.is_some() {
            let Some(service) = &self.provider_session_service else {
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_reclaim_service_unavailable",
                        None,
                    )
                })
                .await)
                    .map(PreflightOutcome::Finished);
            };
            match crate::orm_support::heap_future(|| service.reclaim_after_wait(&lease)).await {
                Ok(claim) => Some((service.clone(), claim)),
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "provider_session_wait_reclaim_failed",
                            None,
                        )
                    })
                    .await)
                        .map(PreflightOutcome::Finished);
                }
            }
        } else {
            None
        };
        // The authoritative final admission of every durable-wait result
        // this turn delivers or replays: after rule resolution, consumption
        // and provider-session reclaim, and with nothing awaited between its
        // answer and the provider executor below.
        let subscription_admission = crate::orm_support::heap_future(|| {
            self.checkpoint_control.admit_subscription_results(&lease)
        })
        .await;
        if let Err(code) = crate::orm_coordinator::apply_subscription_admission(
            subscription_admission,
            &mut provider_plan,
            &mut guard,
        ) {
            if let Some((service, claim)) = &reclaimed {
                let _ = crate::orm_support::heap_future(|| {
                    service.require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                })
                .await;
            }
            return (crate::orm_support::heap_future(|| self.finish_failed(&lease, &guard, code))
                .await)
                .map(PreflightOutcome::Finished);
        }
        Ok(PreflightOutcome::Ready(Box::new(PreparedTurn {
            lease,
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
        })))
    }

    #[allow(clippy::too_many_arguments)]
    async fn revalidate_rules_after_consume(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        scope: &AiScope,
        planned_rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        native_mode: bool,
        uses_byok: bool,
        provider_plan: &mut AiProviderCallPlan,
        changed_code: &str,
        denied_code: &str,
    ) -> Result<Option<AiSupervisedAgentRunOutcome>, AiError> {
        let final_rules = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(lease, scope)
        })
        .await
        {
            Ok(current)
                if current.rules().fingerprint() == planned_rules.fingerprint()
                    && rule_usage.validate(&current).is_ok() =>
            {
                current
            }
            _ => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(lease, guard, changed_code)
                })
                .await)
                    .map(Some);
            }
        };
        if (if native_mode {
            provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
        } else {
            provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
        })
        .is_err()
        {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(lease, guard, denied_code)
            })
            .await)
                .map(Some);
        }
        Ok(None)
    }
}
