//! Durable catch-up-to-watermark replay pages and fallback head checks.

use agql_auth::AuthPrincipal;

use crate::{
    AiError, AiSessionEventEnvelope, AiSessionEventPage, AiSessionEventView, AiSessionId,
    AiSessionService, OrmAiSessionService,
};

pub(super) enum InitialReplayPage {
    ResetRequired {
        target_watermark: i64,
    },
    Page {
        target_watermark: i64,
        page: AiSessionEventPage,
    },
}

pub(super) enum NextReplayPage {
    ResetRequired,
    Page(AiSessionEventPage),
}

pub(super) struct PreparedReplayPage {
    pub(super) envelopes: Vec<AiSessionEventEnvelope>,
    pub(super) reached_watermark: bool,
}

pub(super) enum ReplayHeadStatus {
    ReplayRequired,
    UpToDate,
    AuthorizationRevoked,
}

pub(super) async fn load_initial_page(
    sessions: &OrmAiSessionService,
    principal: &AuthPrincipal,
    session_id: AiSessionId,
    delivered_sequence: i64,
    replay_page_size: i64,
) -> Result<InitialReplayPage, AiError> {
    let page = sessions
        .session_event_page(principal, session_id, delivered_sequence, replay_page_size)
        .await?;
    let target_watermark = page.watermark;
    if target_watermark < delivered_sequence || page.reset_required {
        return Ok(InitialReplayPage::ResetRequired { target_watermark });
    }
    Ok(InitialReplayPage::Page {
        target_watermark,
        page,
    })
}

pub(super) fn prepare_page_deliveries(
    events: Vec<AiSessionEventView>,
    target_watermark: i64,
    delivered_sequence: &mut i64,
) -> PreparedReplayPage {
    let mut envelopes = Vec::with_capacity(events.len());
    let mut crossed_watermark = false;
    for event in events {
        if event.sequence > target_watermark {
            crossed_watermark = true;
            break;
        }
        if event.sequence <= *delivered_sequence {
            continue;
        }
        *delivered_sequence = event.sequence;
        envelopes.push(AiSessionEventEnvelope::delivered(event, target_watermark));
    }
    PreparedReplayPage {
        envelopes,
        reached_watermark: *delivered_sequence >= target_watermark || crossed_watermark,
    }
}

pub(super) async fn load_next_page(
    sessions: &OrmAiSessionService,
    principal: &AuthPrincipal,
    session_id: AiSessionId,
    delivered_sequence: i64,
    replay_page_size: i64,
    has_more: bool,
) -> Result<NextReplayPage, AiError> {
    if !has_more {
        return Ok(NextReplayPage::ResetRequired);
    }
    let page = sessions
        .session_event_page(principal, session_id, delivered_sequence, replay_page_size)
        .await?;
    if page.reset_required {
        return Ok(NextReplayPage::ResetRequired);
    }
    Ok(NextReplayPage::Page(page))
}

pub(super) async fn check_replay_head(
    sessions: &OrmAiSessionService,
    principal: &AuthPrincipal,
    session_id: AiSessionId,
    delivered_sequence: i64,
) -> Result<ReplayHeadStatus, AiError> {
    // Fallback delivery path: a missed or dropped in-process
    // wakeup is otherwise unrecoverable. One bounded
    // authorized head read decides whether to replay.
    match sessions.session_stream_head(principal, session_id).await? {
        Some(head) if head > delivered_sequence => Ok(ReplayHeadStatus::ReplayRequired),
        Some(_) => Ok(ReplayHeadStatus::UpToDate),
        None => Ok(ReplayHeadStatus::AuthorizationRevoked),
    }
}
