use agql_auth::ResolvedPrincipal;
use futures::StreamExt;

use super::types::OpenedWait;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{map_source, source_state_is_invalid};
use crate::orm_subscription_waits::types::{
    AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome,
};
use crate::subscription_waits::AiResolvedReplaySource;
use crate::{
    AiError, AiReplayableSubscriptionEvent, AiReplayableSubscriptionOpenRequest,
    AiReplayableSubscriptionSourceItem, AiRunState,
};

pub(super) enum StreamPollStep {
    Event(AiReplayableSubscriptionEvent),
    Outcome(AiSubscriptionWaitWorkerOutcome),
}

impl OrmAiSubscriptionWaitService {
    pub(super) async fn poll_subscription_event(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        principal: &ResolvedPrincipal,
        resolved: &AiResolvedReplaySource,
    ) -> Result<StreamPollStep, AiError> {
        let remaining_claim_seconds = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        if remaining_claim_seconds <= 0 {
            self.release_claim(claim).await?;
            return Ok(StreamPollStep::Outcome(
                AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                },
            ));
        }
        let open_timeout = std::time::Duration::from_secs(
            u64::try_from(remaining_claim_seconds).map_err(|_| AiError::Conflict)?,
        );
        let stream = tokio::time::timeout(
            open_timeout,
            resolved.source.open(
                principal,
                AiReplayableSubscriptionOpenRequest::new(
                    opened.request.clone(),
                    opened.position.clone(),
                ),
            ),
        )
        .await;
        let mut stream = match stream {
            Err(_) => {
                self.release_claim(claim).await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Waiting {
                        waiter_id: claim.waiter_id,
                    },
                ));
            }
            Ok(Ok(stream)) => stream,
            Ok(Err(crate::AiSubscriptionSourceError::Authorization)) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Closed {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            Ok(Err(crate::AiSubscriptionSourceError::ResetRequired)) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            Ok(Err(crate::AiSubscriptionSourceError::Unavailable)) => {
                self.release_claim(claim).await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Waiting {
                        waiter_id: claim.waiter_id,
                    },
                ));
            }
            Ok(Err(error)) if source_state_is_invalid(&error) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_source_state_invalid",
                )
                .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            Ok(Err(error)) => return Err(map_source(error)),
        };
        let waiter_remaining = opened
            .waiter
            .expires_at
            .saturating_sub(self.clock.now().unix_timestamp());
        let claim_remaining = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        let item_seconds = waiter_remaining.min(claim_remaining);
        if item_seconds <= 0 {
            drop(stream);
            if waiter_remaining <= 0 {
                self.queue_limit_outcome(claim, opened, "timeout", None, None)
                    .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Queued {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            self.release_claim(claim).await?;
            return Ok(StreamPollStep::Outcome(
                AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                },
            ));
        }
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(
                u64::try_from(item_seconds).map_err(|_| AiError::Conflict)?,
            ),
            stream.next(),
        )
        .await;
        let event = match next {
            Err(_) => {
                drop(stream);
                if self.clock.now().unix_timestamp() >= opened.waiter.expires_at {
                    self.queue_limit_outcome(claim, opened, "timeout", None, None)
                        .await?;
                    return Ok(StreamPollStep::Outcome(
                        AiSubscriptionWaitWorkerOutcome::Queued {
                            waiter_id: claim.waiter_id,
                            run_id: claim.run_id,
                        },
                    ));
                }
                self.release_claim(claim).await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Waiting {
                        waiter_id: claim.waiter_id,
                    },
                ));
            }
            Ok(None) | Ok(Some(Err(crate::AiSubscriptionSourceError::Unavailable))) => {
                self.release_claim(claim).await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Waiting {
                        waiter_id: claim.waiter_id,
                    },
                ));
            }
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::ResetRequired)))
            | Ok(Some(Err(crate::AiSubscriptionSourceError::ResetRequired))) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            Ok(Some(Err(crate::AiSubscriptionSourceError::Authorization))) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::Closed {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            Ok(Some(Err(error))) if source_state_is_invalid(&error) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_source_state_invalid",
                )
                .await?;
                return Ok(StreamPollStep::Outcome(
                    AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                        waiter_id: claim.waiter_id,
                        run_id: claim.run_id,
                    },
                ));
            }
            Ok(Some(Err(error))) => return Err(map_source(error)),
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::Event(event)))) => event,
        };
        drop(stream);
        Ok(StreamPollStep::Event(event))
    }
}
