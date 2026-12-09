//! Pre-dispatch rule fencing and adopted checkpoint consumption for supervised turns.

use crate::orm_supervised_coordinator::coordinator::AiSupervisedAgentCoordinator;
use crate::orm_supervised_coordinator::plan::AiSupervisedAgentTurnPlan;
use crate::orm_supervised_coordinator::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentLoopGuard,
    AiAgentRecoveryPhase, AiAgentRuleResolution, AiError, AiProviderCallPlan, AiResolvedRuleSet,
    AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

pub(super) struct PreparedTurnExecution {
    pub(super) lease: AiRunLease,
    pub(super) guard: AiAgentLoopGuard,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) native_mode: bool,
    pub(super) provider_plan: AiProviderCallPlan,
    pub(super) provider_session: Option<crate::AiProviderSessionTurnPlan>,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) planned_rules: AiResolvedRuleSet,
    pub(super) uses_byok: bool,
    pub(super) capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
    pub(super) resumed_checkpoint: bool,
}

pub(super) enum TurnPreflightOutcome {
    Finished(AiSupervisedAgentRunOutcome),
    Ready(Box<PreparedTurnExecution>),
}

enum AdoptedCheckpoint<'a> {
    Supervised(&'a AiAdoptedSupervisedToolBatch),
    Automatic(&'a AiAdoptedAutomaticMutationBatch),
    Subscription(&'a crate::AiAdoptedReadOnlyToolBatch),
}

fn project_plan_rule_usage(
    provider_plan: &AiProviderCallPlan,
    native_mode: bool,
    resolution: &AiAgentRuleResolution,
    usage: AiRuleRunUsage,
    uses_byok: bool,
) -> Result<AiRuleRunUsage, AiError> {
    if native_mode {
        provider_plan.project_classified_rule_usage(resolution, usage, uses_byok)
    } else {
        provider_plan.project_supervised_rule_usage(resolution, usage, uses_byok)
    }
}

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare_turn_execution(
        &self,
        mut lease: AiRunLease,
        guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        mut rule_usage: AiRuleRunUsage,
        adopted: Option<&AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
    ) -> Result<TurnPreflightOutcome, AiError> {
        if !guard.can_begin_provider_turn() {
            return crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_provider_turn_limit_reached")
            })
            .await
            .map(TurnPreflightOutcome::Finished);
        }
        let native_mode = plan.native;
        let (
            provider_plan,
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
            _ => {
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_plan_stale")
                })
                .await
                .map(TurnPreflightOutcome::Finished);
            }
        };
        let started_usage = match rule_usage.validate(&resolution) {
            Ok(usage) => usage,
            Err(_) => {
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_duration_exceeded")
                })
                .await
                .map(TurnPreflightOutcome::Finished);
            }
        };
        if project_plan_rule_usage(
            &provider_plan,
            native_mode,
            &resolution,
            started_usage,
            uses_byok,
        )
        .is_err()
        {
            return crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_rule_plan_denied")
            })
            .await
            .map(TurnPreflightOutcome::Finished);
        }
        rule_usage = started_usage;
        let checkpoint = if let Some(adopted) = adopted {
            Some(AdoptedCheckpoint::Supervised(adopted))
        } else if let Some(adopted) = adopted_automatic {
            Some(AdoptedCheckpoint::Automatic(adopted))
        } else {
            adopted_subscription.map(AdoptedCheckpoint::Subscription)
        };
        let resumed_checkpoint = checkpoint.is_some();
        if let Some(checkpoint) = checkpoint
            && let Some(outcome) = self
                .consume_adopted_checkpoint(
                    &mut lease,
                    &guard,
                    &provider_plan,
                    native_mode,
                    &scope,
                    &planned_rules,
                    rule_usage,
                    uses_byok,
                    checkpoint,
                )
                .await?
        {
            return Ok(TurnPreflightOutcome::Finished(outcome));
        }
        Ok(TurnPreflightOutcome::Ready(Box::new(
            PreparedTurnExecution {
                lease,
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
            },
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn consume_adopted_checkpoint(
        &self,
        lease: &mut AiRunLease,
        guard: &AiAgentLoopGuard,
        provider_plan: &AiProviderCallPlan,
        native_mode: bool,
        scope: &AiScope,
        planned_rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        uses_byok: bool,
        checkpoint: AdoptedCheckpoint<'_>,
    ) -> Result<Option<AiSupervisedAgentRunOutcome>, AiError> {
        let (consume_failed_code, rule_changed_code, rule_denied_code, consumed) = match checkpoint
        {
            AdoptedCheckpoint::Supervised(adopted) => (
                "supervised_checkpoint_consumption_failed",
                "supervised_rule_changed_after_consume",
                "supervised_rule_denied_after_consume",
                crate::orm_support::heap_future(|| self.checkpoint_control.consume(lease, adopted))
                    .await,
            ),
            AdoptedCheckpoint::Automatic(adopted) => (
                "automatic_checkpoint_consumption_failed",
                "automatic_rule_changed_after_consume",
                "automatic_rule_denied_after_consume",
                crate::orm_support::heap_future(|| {
                    self.checkpoint_control.consume_automatic(lease, adopted)
                })
                .await,
            ),
            AdoptedCheckpoint::Subscription(adopted) => (
                "subscription_checkpoint_consumption_failed",
                "subscription_rule_changed_after_consume",
                "subscription_rule_denied_after_consume",
                crate::orm_support::heap_future(|| {
                    self.checkpoint_control.consume_subscription(lease, adopted)
                })
                .await,
            ),
        };
        *lease = match consumed {
            Ok(renewed) => renewed,
            Err(_) => {
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        consume_failed_code,
                        None,
                    )
                })
                .await
                .map(Some);
            }
        };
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
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(lease, guard, rule_changed_code)
                })
                .await
                .map(Some);
            }
        };
        if project_plan_rule_usage(
            provider_plan,
            native_mode,
            &final_rules,
            rule_usage,
            uses_byok,
        )
        .is_err()
        {
            return crate::orm_support::heap_future(|| {
                self.finish_failed(lease, guard, rule_denied_code)
            })
            .await
            .map(Some);
        }
        Ok(None)
    }
}
