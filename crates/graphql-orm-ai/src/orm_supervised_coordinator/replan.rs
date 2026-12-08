//! Bounded one-shot replanning for unstarted static-offering quota denials.

use time::Duration;

use super::coordinator::AiSupervisedAgentCoordinator;
use super::plan::AiSupervisedAgentTurnPlan;
use super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiResolvedRuleSet, AiRunLease,
    AiToolResultEgressRoute,
};

pub(super) enum UnstartedReplanOutcome {
    NoReplacement,
    Retry(Box<AiSupervisedAgentTurnPlan>),
    Finished(AiSupervisedAgentRunOutcome),
}

impl AiSupervisedAgentCoordinator {
    pub(super) async fn handle_unstarted_budget_denial_replan(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        context: &crate::AiUnstartedStaticOfferingReplan,
        uses_byok: bool,
        route: &AiToolResultEgressRoute,
        planned_rules: &AiResolvedRuleSet,
    ) -> Result<UnstartedReplanOutcome, AiError> {
        if context.ready_for_callback().is_err() {
            return crate::orm_support::heap_future(|| {
                self.finish_recovery(
                    lease,
                    guard,
                    AiAgentRecoveryPhase::ProviderTurn,
                    "unstarted_static_offering_plan_still_frozen",
                    None,
                )
            })
            .await
            .map(UnstartedReplanOutcome::Finished);
        }
        if crate::orm_support::heap_future(|| self.run_control.cancellation(lease))
            .await?
            .is_some()
        {
            return Ok(UnstartedReplanOutcome::Finished(
                AiSupervisedAgentRunOutcome::Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                },
            ));
        }
        let cleanup_is_current = if let Some(service) = &self.provider_session_service {
            context
                .validate_unstarted_cleanup(lease, service.as_ref(), self.clock.now())
                .await
                .is_ok()
        } else {
            false
        };
        if !cleanup_is_current {
            return crate::orm_support::heap_future(|| {
                self.finish_recovery(
                    lease,
                    guard,
                    AiAgentRecoveryPhase::ProviderTurn,
                    "unstarted_static_offering_cleanup_not_proved",
                    None,
                )
            })
            .await
            .map(UnstartedReplanOutcome::Finished);
        }
        let replacement = crate::orm_support::heap_future(|| {
            self.replan_unstarted_static_offering_bounded(lease, guard.provider_turns(), context)
        })
        .await;
        if crate::orm_support::heap_future(|| self.run_control.cancellation(lease))
            .await?
            .is_some()
        {
            return Ok(UnstartedReplanOutcome::Finished(
                AiSupervisedAgentRunOutcome::Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                },
            ));
        }
        let replacement = match replacement {
            Ok(replacement) => replacement,
            Err(_) => {
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(lease, guard, "unstarted_static_offering_replan_refused")
                })
                .await
                .map(UnstartedReplanOutcome::Finished);
            }
        };
        if let Some(next) = replacement {
            if !next.native
                || next.uses_byok != uses_byok
                || next.result_egress_route != *route
                || next.rules.fingerprint() != planned_rules.fingerprint()
                || next
                    .capability_delivery
                    .as_ref()
                    .zip(next.provider_session.as_ref())
                    .is_none_or(|(delivery, session)| {
                        context
                            .validate_replacement(&next.provider_call, delivery, session)
                            .is_err()
                    })
            {
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(lease, guard, "unstarted_static_offering_replan_invalid")
                })
                .await
                .map(UnstartedReplanOutcome::Finished);
            }
            return Ok(UnstartedReplanOutcome::Retry(Box::new(next)));
        }
        Ok(UnstartedReplanOutcome::NoReplacement)
    }

    async fn replan_unstarted_static_offering_bounded(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        context: &crate::AiUnstartedStaticOfferingReplan,
    ) -> Result<Option<AiSupervisedAgentTurnPlan>, AiError> {
        let remaining = lease.lease_expires_at() - self.clock.now();
        if !remaining.is_positive() {
            return Err(AiError::Conflict);
        }
        let deadline =
            tokio::time::Instant::now() + remaining.min(Duration::seconds(30)).unsigned_abs();
        let operation = async {
            let callback = self.planner.replan_unstarted_static_offering(
                lease,
                provider_turns,
                context.clone(),
            );
            tokio::pin!(callback);
            let replacement = loop {
                tokio::select! {
                    result = &mut callback => break result?,
                    cancellation = self.run_control.wait_for_cancellation(
                        lease, std::time::Duration::from_millis(250),
                    ) => {
                        if cancellation?.is_some()
                            || self.clock.now() >= lease.lease_expires_at()
                        {
                            return Err(AiError::Conflict);
                        }
                    }
                }
            };
            // No renewal occurs while the host plans. A completed callback does not
            // authorize a replacement after cancellation, expiry or changed custody.
            if self.clock.now() >= lease.lease_expires_at()
                || self.run_control.cancellation(lease).await?.is_some()
            {
                return Err(AiError::Conflict);
            }
            context
                .validate_current_unstarted_cleanup(
                    lease,
                    self.provider_session_service
                        .as_deref()
                        .ok_or(AiError::Conflict)?,
                    self.clock.now(),
                )
                .await?;
            Ok(replacement)
        };
        let replacement = tokio::time::timeout_at(deadline, operation)
            .await
            .map_err(|_| AiError::ProviderFailed)??;
        // A non-yielding host callback must also fail the same monotonic bound.
        if tokio::time::Instant::now() >= deadline {
            return Err(AiError::ProviderFailed);
        }
        Ok(replacement)
    }
}
