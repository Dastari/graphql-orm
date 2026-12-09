//! `AiInboxService` implementation and live reauthorizing event stream.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, MissedTickBehavior};

use super::OrmAiInboxService;
use crate::orm_support::principal_identity;
use crate::{
    AiError, AiInboxEventEnvelope, AiInboxEventPage, AiInboxEventStream, AiInboxService,
    AiInboxWakeup,
};

#[async_trait]
impl AiInboxService for OrmAiInboxService {
    async fn inbox_event_page(
        &self,
        principal: &AuthPrincipal,
        after_sequence: i64,
        first: i64,
    ) -> Result<AiInboxEventPage, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.event_page(principal, after_sequence, first).await
    }

    async fn inbox_events(
        &self,
        principal: AuthPrincipal,
        after_sequence: i64,
    ) -> Result<AiInboxEventStream, AiError> {
        if after_sequence < 0
            || after_sequence > i64::from(i32::MAX)
            || self.reauthorization_interval.is_zero()
            || !(1..=500).contains(&self.replay_page_size)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI inbox subscription bounds".to_owned(),
            ));
        }
        let (principal_reference, principal) = crate::principal_projection::admit_stream(
            self.principal_projection.as_deref(),
            self.principal_resolver.as_ref(),
            principal,
        )
        .await?;
        let (principal_kind, principal_subject) = principal_identity(&principal);
        let principal_subject = principal_subject.to_owned();
        let mut wakeups = self
            .database
            .ensure_event_sender::<AiInboxWakeup>()
            .subscribe();
        let service = self.clone_for_stream();
        let resolver = self.principal_resolver.clone();
        let reauthorization_interval = self.reauthorization_interval;
        let replay_page_size = self.replay_page_size;

        Ok(Box::pin(async_stream::try_stream! {
            let mut current_principal = principal;
            let mut delivered_sequence = after_sequence;
            let mut replay_required = true;
            let mut reauthorize = tokio::time::interval_at(
                Instant::now() + reauthorization_interval,
                reauthorization_interval,
            );
            reauthorize.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                if replay_required {
                    let mut page = service
                        .event_page(&current_principal, delivered_sequence, replay_page_size)
                        .await?;
                    let target_watermark = page.watermark;
                    if target_watermark < delivered_sequence || page.reset_required {
                        yield AiInboxEventEnvelope {
                            event: None,
                            watermark: target_watermark,
                            reset_required: true,
                        };
                        return;
                    }
                    loop {
                        let mut crossed_watermark = false;
                        for event in page.events {
                            if event.sequence > target_watermark {
                                crossed_watermark = true;
                                break;
                            }
                            if event.sequence <= delivered_sequence {
                                continue;
                            }
                            delivered_sequence = event.sequence;
                            yield AiInboxEventEnvelope {
                                event: Some(event),
                                watermark: target_watermark,
                                reset_required: false,
                            };
                        }
                        if delivered_sequence >= target_watermark || crossed_watermark {
                            break;
                        }
                        if !page.has_more {
                            yield AiInboxEventEnvelope {
                                event: None,
                                watermark: target_watermark,
                                reset_required: true,
                            };
                            return;
                        }
                        page = service
                            .event_page(&current_principal, delivered_sequence, replay_page_size)
                            .await?;
                        if page.reset_required {
                            yield AiInboxEventEnvelope {
                                event: None,
                                watermark: target_watermark,
                                reset_required: true,
                            };
                            return;
                        }
                    }
                    replay_required = false;
                }

                let should_reauthorize = tokio::select! {
                    _ = reauthorize.tick() => true,
                    wakeup = wakeups.recv() => {
                        match wakeup {
                            Ok(wakeup)
                                if wakeup.principal_kind == principal_kind
                                    && wakeup.principal_subject == principal_subject
                                    && wakeup.sequence > delivered_sequence =>
                            {
                                replay_required = true;
                            }
                            Ok(_) => {}
                            Err(RecvError::Lagged(_)) => replay_required = true,
                            Err(RecvError::Closed) => return,
                        }
                        false
                    }
                };
                if should_reauthorize {
                    let resolved = crate::principal_projection::resolve_current_reference(resolver.as_ref(), &principal_reference)
                        .await
                        .map_err(|_| AiError::ReauthorizationFailed)?;
                    if !crate::principal_projection::resolved_identity_matches(
                        &resolved,
                        &principal_reference,
                    ) {
                        Err(AiError::ReauthorizationFailed)?;
                    }
                    current_principal = resolved.into_principal();
                    let (current_kind, current_subject) = principal_identity(&current_principal);
                    if current_kind != principal_kind || current_subject != principal_subject {
                        Err(AiError::ReauthorizationFailed)?;
                    }
                    replay_required = true;
                }
            }
        }))
    }
}
