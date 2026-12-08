use agql_auth::AuthPrincipal;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::orm_support::principal_identity;
use crate::persistence::{AiSessionRecord, AiSessionTriageRecord, AiSessionVisitRecord};
use crate::{
    AiError, AiSessionSettledOverride, AiSessionTriageEntry, AiSessionTriageView,
    AiSessionVisitView,
};

pub(super) fn build_triage_view(
    session: &AiSessionRecord,
    triage: Option<&AiSessionTriageRecord>,
    visit: Option<&AiSessionVisitRecord>,
    now: i64,
) -> Result<AiSessionTriageView, AiError> {
    let settled_override = match triage.and_then(|row| row.settled_override.as_deref()) {
        Some(raw) => {
            Some(AiSessionSettledOverride::from_persisted(raw).ok_or(AiError::PersistenceFailed)?)
        }
        None => None,
    };
    let settled_at = triage.and_then(|row| row.settled_at);
    let unsettled_at = triage.and_then(|row| row.unsettled_at);
    let pinned_at = triage.and_then(|row| row.pinned_at);
    let pin_order_key = pinned_at.and_then(|_| triage.and_then(|row| row.pin_order_key.clone()));
    let raw_snoozed_until = triage.and_then(|row| row.snoozed_until);
    let raw_last_wake = triage.and_then(|row| row.last_snooze_wake_at);
    let (snoozed, snoozed_until, last_snooze_wake_at) = match raw_snoozed_until {
        Some(until) if until > now => (true, Some(until), raw_last_wake),
        Some(elapsed_until) => (
            false,
            None,
            Some(raw_last_wake.map_or(elapsed_until, |prev| prev.max(elapsed_until))),
        ),
        None => (false, None, raw_last_wake),
    };
    let last_visited_at = visit.and_then(|row| row.last_visited_at);
    let marked_unread_at = visit.and_then(|row| row.marked_unread_at);
    let unread = is_session_unread(session, visit);
    let updated_at = match (
        triage.map(|row| row.last_updated_at),
        visit.map(|row| row.last_updated_at),
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    Ok(AiSessionTriageView {
        session_id: session.id,
        settled: settled_at.is_some(),
        settled_at,
        settled_override,
        unsettled_at,
        pinned: pinned_at.is_some(),
        pinned_at,
        pin_order_key,
        snoozed,
        snoozed_until,
        last_snooze_wake_at,
        last_visited_at,
        marked_unread_at,
        unread,
        updated_at,
    })
}

pub(super) fn build_visit_view(
    session: &AiSessionRecord,
    visit: &AiSessionVisitRecord,
) -> AiSessionVisitView {
    AiSessionVisitView {
        session_id: session.id,
        last_visited_at: visit.last_visited_at,
        marked_unread_at: visit.marked_unread_at,
        unread: is_session_unread(session, Some(visit)),
        updated_at: visit.last_updated_at,
    }
}

fn is_session_unread(session: &AiSessionRecord, visit: Option<&AiSessionVisitRecord>) -> bool {
    match visit {
        Some(visit) => {
            if visit.marked_unread_at.is_some() {
                return true;
            }
            if let Some(visited_at) = visit.last_visited_at {
                session.last_activity_at > visited_at
                    || visit
                        .last_visited_stream_head
                        .is_some_and(|head| session.stream_head > head)
            } else {
                session.stream_head > 0 || session.message_head > 0
            }
        }
        None => session.stream_head > 0 || session.message_head > 0,
    }
}

pub(super) fn compare_triage_entries(
    left: &AiSessionTriageEntry,
    right: &AiSessionTriageEntry,
) -> std::cmp::Ordering {
    match (left.triage.pinned, right.triage.pinned) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (true, true) => left
            .triage
            .pin_order_key
            .as_deref()
            .unwrap_or("")
            .cmp(right.triage.pin_order_key.as_deref().unwrap_or(""))
            .then_with(|| {
                left.triage
                    .pinned_at
                    .unwrap_or(i64::MAX)
                    .cmp(&right.triage.pinned_at.unwrap_or(i64::MAX))
            })
            .then_with(|| left.session.id.cmp(&right.session.id)),
        (false, false) => right
            .session
            .last_activity_at
            .cmp(&left.session.last_activity_at)
            .then_with(|| right.session.id.cmp(&left.session.id)),
    }
}

pub(super) fn normalize_pin_order_key(key: String, max_bytes: usize) -> Result<String, AiError> {
    let key = key.trim().to_owned();
    if key.is_empty() || key.len() > max_bytes || key.chars().any(char::is_control) {
        return Err(AiError::InvalidInput("invalid pin order key".to_owned()));
    }
    Ok(key)
}

pub(super) fn default_pin_order_key(pinned_at: i64, session_id: Uuid) -> String {
    format!("~{:020}:{session_id}", pinned_at.max(0))
}

pub(super) fn is_owner(principal: &AuthPrincipal, session: &AiSessionRecord) -> bool {
    let (kind, subject) = principal_identity(principal);
    session.owner_principal_kind == kind && session.owner_subject == subject
}

pub(crate) fn triage_record_id(
    session_id: Uuid,
    principal_kind: &str,
    principal_subject: &str,
) -> Uuid {
    deterministic_principal_session_id(
        b"graphql-orm-ai/session-triage/v1\0",
        session_id,
        principal_kind,
        principal_subject,
    )
}

pub(crate) fn visit_record_id(
    session_id: Uuid,
    principal_kind: &str,
    principal_subject: &str,
) -> Uuid {
    deterministic_principal_session_id(
        b"graphql-orm-ai/session-visit/v1\0",
        session_id,
        principal_kind,
        principal_subject,
    )
}

fn deterministic_principal_session_id(
    domain: &[u8],
    session_id: Uuid,
    principal_kind: &str,
    principal_subject: &str,
) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(session_id.as_bytes());
    hash.update(b"\0");
    hash.update((principal_kind.len() as u64).to_be_bytes());
    hash.update(principal_kind.as_bytes());
    hash.update(b"\0");
    hash.update((principal_subject.len() as u64).to_be_bytes());
    hash.update(principal_subject.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
