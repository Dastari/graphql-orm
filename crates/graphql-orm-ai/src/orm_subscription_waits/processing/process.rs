//! Processing of one claimed wait from its replay position.

use futures::StreamExt;

use super::open_claim::OpenClaimError;
use crate::orm_runs::missing_row_failure;
use crate::orm_subscription_waits::conditions::condition_matches;
use crate::orm_subscription_waits::outcomes::{OutcomeQueueError, refusal_close_reason};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{enforce_size, map_source, source_state_is_invalid};
use crate::orm_subscription_waits::types::{
    AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome,
};
use crate::{
    AiError, AiReplayableSubscriptionOpenRequest, AiReplayableSubscriptionSourceItem, AiRunState,
};

impl OrmAiSubscriptionWaitService {
    /// Processes at most one durable waiter through replay-then-live.
    ///
    /// One pass opens the replay source and consumes at most one item. The
    /// source timeout is strictly shorter than the waiter-worker claim, so a
    /// stream is always dropped before another worker can reclaim the row.
    /// The suspended run owns no run/coordinator/provider lease.
    ///
    /// # Errors
    ///
    /// Returns only safe service errors. A refusal (a revoked principal, a
    /// policy denial, a stale capability) closes the wait and is an `Ok`
    /// outcome. Source unavailability while the stream opens or is read
    /// releases the waiter for replay; retention reset is durably
    /// recovery-required.
    ///
    /// [`AiError::PersistenceFailed`] and [`AiError::RuntimeNotReady`] decided
    /// nothing: the database, the identity service or the source could not
    /// answer, or a linked row could not be read. Nothing was delivered, the
    /// claim lapses after its lease time and the next one tries again. A wait
    /// that still fails one hour after its own timeout closes as
    /// `recovery_required` with `subscription_wait_overdue`, which is an
    /// [`AiSubscriptionWaitWorkerOutcome::RecoveryRequired`] outcome.
    pub async fn process_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let Some(claim) = self.claim_next(worker_id).await? else {
            return Ok(AiSubscriptionWaitWorkerOutcome::Idle);
        };
        self.process_claim(claim).await
    }

    pub(in crate::orm_subscription_waits) async fn process_claim(
        &self,
        claim: AiSubscriptionWaitClaim,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        match Box::pin(self.process_claim_once(&claim)).await {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                let error = missing_row_failure(self.database(), error).await;
                self.leave_to_next_claim(&claim, error).await
            }
        }
    }

    /// One pass over a claimed wait. An error is a failure that decided nothing
    /// about the wait: every refusal has closed it before this returns.
    async fn process_claim_once(
        &self,
        claim: &AiSubscriptionWaitClaim,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let opened = match self.open_claim(claim).await {
            Ok(opened) => opened,
            // No later claim can read damaged content differently.
            Err(OpenClaimError::StoredStateInvalid) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_wait_graph_invalid",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Err(OpenClaimError::Other(error)) if refusal_close_reason(&error).is_some() => {
                return self.close_refused(claim, error).await;
            }
            Err(OpenClaimError::Other(error)) => return Err(error),
        };
        if opened.waiter.expires_at <= self.clock.now().unix_timestamp() {
            return self.queue_timeout(claim, &opened).await;
        }
        let current = async {
            let principal = self
                .runtime
                .resolve_durable_principal(&opened.principal_reference)
                .await?;
            self.ensure_fresh(&principal, &opened.principal_reference)?;
            let resolved = self.sources.resolve_compiled(&opened.descriptor)?;
            Ok::<_, AiError>((principal, resolved))
        };
        let (principal, resolved) = match current.await {
            Ok(current) => current,
            Err(error) => return self.close_refused(claim, error).await,
        };
        let remaining_claim_seconds = claim
            .claim_expires_at
            .unix_timestamp()
            .saturating_sub(self.clock.now().unix_timestamp())
            .saturating_sub(1);
        if remaining_claim_seconds <= 0 {
            self.release_claim(claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
        }
        let open_timeout = std::time::Duration::from_secs(
            u64::try_from(remaining_claim_seconds).map_err(|_| AiError::Conflict)?,
        );
        let stream = tokio::time::timeout(
            open_timeout,
            resolved.source.open(
                &principal,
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
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Ok(stream)) => stream,
            Ok(Err(crate::AiSubscriptionSourceError::Authorization)) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(crate::AiSubscriptionSourceError::ResetRequired)) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Err(crate::AiSubscriptionSourceError::Unavailable)) => {
                self.release_claim(claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Err(error)) if source_state_is_invalid(&error) => {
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
                return self.queue_timeout(claim, &opened).await;
            }
            self.release_claim(claim).await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: claim.waiter_id,
            });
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
                    return self.queue_timeout(claim, &opened).await;
                }
                self.release_claim(claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(None) | Ok(Some(Err(crate::AiSubscriptionSourceError::Unavailable))) => {
                self.release_claim(claim).await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                });
            }
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::ResetRequired)))
            | Ok(Some(Err(crate::AiSubscriptionSourceError::ResetRequired))) => {
                self.close_claim(
                    claim,
                    AiRunState::RecoveryRequired,
                    "subscription_reset_required",
                )
                .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(crate::AiSubscriptionSourceError::Authorization))) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Ok(Some(Err(error))) if source_state_is_invalid(&error) => {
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
            Ok(Some(Err(error))) => return Err(map_source(error)),
            Ok(Some(Ok(AiReplayableSubscriptionSourceItem::Event(event)))) => event,
        };
        drop(stream);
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
                .resolve_durable_principal(&opened.principal_reference)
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
                Err(error) => return Err(OutcomeQueueError::Other(map_source(error))),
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
                self.queue_event_outcome(claim, &opened, &event, validated)
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            if examined >= opened.waiter.maximum_events {
                self.queue_limit_outcome(
                    claim,
                    &opened,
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
            self.advance_cursor_and_release(claim, &opened, &event)
                .await?;
            Ok::<_, OutcomeQueueError>(AiSubscriptionWaitWorkerOutcome::Waiting {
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
            Ok(Err(OutcomeQueueError::AuditedEgressDenied)) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_egress_denied")
                    .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Ok(Err(OutcomeQueueError::Other(error))) if refusal_close_reason(&error).is_some() => {
                self.close_refused(claim, error).await
            }
            Ok(Err(OutcomeQueueError::Other(
                AiError::InvalidInput(_) | AiError::ToolExecutionFailed,
            ))) => {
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
            Ok(Err(OutcomeQueueError::Other(error))) => Err(error),
            // Slow checks decide nothing. The cursor has not moved, so the
            // next claim replays the same event.
            Err(_) => {
                self.release_claim(claim).await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Waiting {
                    waiter_id: claim.waiter_id,
                })
            }
        }
    }
}
