use super::types::OpenedWait;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{
    condition_matches, enforce_size, map_source, source_state_is_invalid,
};
use crate::orm_subscription_waits::types::{
    AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome,
};
use crate::subscription_waits::AiResolvedReplaySource;
use crate::{AiError, AiReplayableSubscriptionEvent, AiRunState};

impl OrmAiSubscriptionWaitService {
    pub(super) async fn process_subscription_event(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        resolved: &AiResolvedReplaySource,
        event: AiReplayableSubscriptionEvent,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let remaining = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp());
        let post_event_seconds = remaining / 2;
        if post_event_seconds <= 0 {
            self.release_claim(claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let post_event = async {
            let principal = self
                .runtime
                .resolve_current_principal(&opened.principal_reference)
                .await?;
            self.ensure_fresh(&principal, &opened.principal_reference)?;
            let preauthorization = self
                .runtime
                .preauthorize_compiled_subscription(
                    &opened.principal_reference,
                    &opened.descriptor,
                    &opened.request,
                )
                .await?;
            self.ensure_fresh(preauthorization.principal(), &opened.principal_reference)?;
            let response = resolved
                .source
                .authorize_event(preauthorization.principal(), &opened.request, &event)
                .await;
            let response = match response {
                Ok(response) => response,
                Err(crate::AiSubscriptionSourceError::Authorization) => {
                    self.close_claim(claim, AiRunState::Failed, "subscription_authority_revoked")
                        .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                Err(error) if source_state_is_invalid(&error) => {
                    self.close_claim(
                        claim,
                        AiRunState::RecoveryRequired,
                        "subscription_source_state_invalid",
                    )
                    .await?;
                    return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    });
                }
                Err(error) => return Err(map_source(error)),
            };
            let validated = self.runtime.validate_compiled_subscription_event(
                &opened.descriptor,
                &opened.disclosure_schema,
                response,
                &preauthorization,
            )?;
            let model_output = validated.model_output();
            enforce_size(&model_output, self.limits.maximum_event_bytes)?;
            let matches = condition_matches(
                opened
                    .request
                    .contract
                    .semantic_operation()
                    .ok_or(AiError::Conflict)?
                    .field_name(),
                opened.condition.as_ref(),
                &validated.response().data,
            )?;
            let examined = opened
                .waiter
                .events_examined
                .checked_add(1)
                .ok_or(AiError::PersistenceFailed)?;
            if matches {
                self.queue_event_outcome(claim, opened, &event, validated)
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            if examined >= opened.waiter.maximum_events {
                self.queue_limit_outcome(
                    claim,
                    opened,
                    "event_limit",
                    Some(&event),
                    Some(&validated),
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            self.advance_cursor_and_release(claim, opened, &event)
                .await?;
            Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            })
        };
        match tokio::time::timeout(
            std::time::Duration::from_secs(
                u64::try_from(post_event_seconds).map_err(|_| AiError::Conflict)?,
            ),
            post_event,
        )
        .await
        {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed)) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(
                AiError::InvalidInput(_)
                | AiError::ToolExecutionFailed
                | AiError::PersistenceFailed,
            )) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_event_validation_failed",
                )
                .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(error)) => Err(error),
            Err(_) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_claim_deadline_exceeded",
                )
                .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
        }
    }
}
