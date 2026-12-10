//! Subscription stream admission, wakeup selection, and delivery loop.

use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, MissedTickBehavior};

use super::reauthorization::{ReauthorizationGraceState, ReauthorizationOutcome};
use super::replay::{
    InitialReplayPage, NextReplayPage, ReplayHeadStatus, check_replay_head, load_initial_page,
    load_next_page, prepare_page_deliveries,
};
use super::service::OrmAiSubscriptionService;
use crate::{
    AiError, AiSessionEventEnvelope, AiSessionEventStream, AiSessionId, AiSessionStreamClose,
    AiSessionWakeup,
};

enum Tick {
    Reauthorize,
    ReplayCheck,
    Wakeup,
    WakeupChannelClosed,
}

impl OrmAiSubscriptionService {
    pub(super) async fn open_session_events(
        &self,
        principal: agql_auth::AuthPrincipal,
        session_id: AiSessionId,
        after_sequence: i64,
    ) -> Result<AiSessionEventStream, AiError> {
        if after_sequence < 0
            || self.reauthorization_interval.is_zero()
            || self.replay_check_interval.is_zero()
            || !(1..=500).contains(&self.replay_page_size)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI subscription bounds".to_owned(),
            ));
        }
        let (principal_reference, principal) = crate::principal_projection::admit_stream(
            self.sessions.principal_projection(),
            self.principal_resolver.as_ref(),
            principal,
        )
        .await?;
        let mut wakeups = self
            .sessions
            .custody_database()
            .ensure_event_sender::<AiSessionWakeup>()
            .subscribe();
        let sessions = self.sessions.clone();
        let resolver = self.principal_resolver.clone();
        let reauthorization_interval = self.reauthorization_interval;
        let reauthorization_grace = self.reauthorization_grace;
        let replay_check_interval = self.replay_check_interval;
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
            let mut replay_check = tokio::time::interval_at(
                Instant::now() + replay_check_interval,
                replay_check_interval,
            );
            replay_check.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut reauthorization_grace_state = ReauthorizationGraceState::new(
                reauthorization_grace,
                replay_check_interval,
            );

            loop {
                if replay_required {
                    let (target_watermark, mut page) = match load_initial_page(
                        sessions.as_ref(),
                        &current_principal,
                        session_id,
                        delivered_sequence,
                        replay_page_size,
                    )
                    .await?
                    {
                        InitialReplayPage::ResetRequired { target_watermark } => {
                            yield AiSessionEventEnvelope::ended(
                                AiSessionStreamClose::ResetRequired,
                                target_watermark,
                            );
                            return;
                        }
                        InitialReplayPage::Page {
                            target_watermark,
                            page,
                        } => (target_watermark, page),
                    };

                    loop {
                        let prepared = prepare_page_deliveries(
                            page.events,
                            target_watermark,
                            &mut delivered_sequence,
                        );
                        for envelope in prepared.envelopes {
                            yield envelope;
                        }
                        if prepared.reached_watermark {
                            break;
                        }
                        match load_next_page(
                            sessions.as_ref(),
                            &current_principal,
                            session_id,
                            delivered_sequence,
                            replay_page_size,
                            page.has_more,
                        )
                        .await?
                        {
                            NextReplayPage::ResetRequired => {
                                yield AiSessionEventEnvelope::ended(
                                    AiSessionStreamClose::ResetRequired,
                                    target_watermark,
                                );
                                return;
                            }
                            NextReplayPage::Page(next_page) => page = next_page,
                        }
                    }
                    replay_required = false;
                }

                let tick = tokio::select! {
                    _ = reauthorize.tick() => Tick::Reauthorize,
                    _ = replay_check.tick() => Tick::ReplayCheck,
                    wakeup = wakeups.recv() => {
                        match wakeup {
                            Ok(wakeup)
                                if wakeup.session_id == session_id.0
                                    && wakeup.sequence > delivered_sequence =>
                            {
                                replay_required = true;
                                Tick::Wakeup
                            }
                            Ok(_) => Tick::Wakeup,
                            Err(RecvError::Lagged(_)) => {
                                replay_required = true;
                                Tick::Wakeup
                            }
                            Err(RecvError::Closed) => Tick::WakeupChannelClosed,
                        }
                    }
                };

                match tick {
                    Tick::Wakeup => {}
                    Tick::WakeupChannelClosed => {
                        // Durable history is intact; only the process-local
                        // hint path is gone. Tell the client so it can
                        // resubscribe instead of reading silence.
                        yield AiSessionEventEnvelope::ended(
                            AiSessionStreamClose::WakeupChannelClosed,
                            delivered_sequence,
                        );
                        return;
                    }
                    Tick::ReplayCheck => {
                        match check_replay_head(
                            sessions.as_ref(),
                            &current_principal,
                            session_id,
                            delivered_sequence,
                        )
                        .await?
                        {
                            ReplayHeadStatus::ReplayRequired => replay_required = true,
                            ReplayHeadStatus::UpToDate => {}
                            ReplayHeadStatus::AuthorizationRevoked => {
                                yield AiSessionEventEnvelope::ended(
                                    AiSessionStreamClose::AuthorizationRevoked,
                                    delivered_sequence,
                                );
                                Err(AiError::Forbidden)?;
                            }
                        }
                    }
                    Tick::Reauthorize => {
                        match reauthorization_grace_state
                            .reauthorize(
                                resolver.as_ref(),
                                &principal_reference,
                                &mut current_principal,
                                sessions.as_ref(),
                                session_id,
                            )
                            .await?
                        {
                            ReauthorizationOutcome::Refreshed => {}
                            ReauthorizationOutcome::RetryAt(next) => {
                                reauthorize = tokio::time::interval_at(
                                    next,
                                    reauthorization_interval,
                                );
                                reauthorize
                                    .set_missed_tick_behavior(MissedTickBehavior::Skip);
                            }
                            ReauthorizationOutcome::Close { reason, error } => {
                                yield AiSessionEventEnvelope::ended(reason, delivered_sequence);
                                Err(error)?;
                            }
                        }
                    }
                }
            }
        }))
    }
}
