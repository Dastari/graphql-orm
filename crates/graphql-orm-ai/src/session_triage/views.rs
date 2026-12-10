use async_graphql::{Enum, SimpleObject};
use uuid::Uuid;

#[cfg(doc)]
use super::AiSessionTriageService;
use crate::AiSessionView;

/// Closed settle override state for a principal's view of one session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiSessionSettledOverride {
    /// Session is settled and currently needs no user attention.
    Settled,
    /// Settle was requested while a run was executing and applies cleanly at
    /// turn end unless a failure, pending approval, or new message arrives.
    PendingTurnEnd,
    /// Session was explicitly unsettled or automatically returned to active
    /// after a failed turn, pending approval, or newly queued user message.
    Unsettled,
}

impl AiSessionSettledOverride {
    /// Stable durable storage representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Settled => "settled",
            Self::PendingTurnEnd => "pending_turn_end",
            Self::Unsettled => "unsettled",
        }
    }

    /// Parses one stable durable storage value.
    pub const fn from_persisted(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"settled" => Some(Self::Settled),
            b"pending_turn_end" => Some(Self::PendingTurnEnd),
            b"unsettled" => Some(Self::Unsettled),
            _ => None,
        }
    }
}

/// Per-principal triage and visit/unread state for one authorized session.
///
/// This projection reflects only the calling principal's own state on a session
/// currently visible to that principal. It grants no session, scope, or
/// execution authority.
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionTriageView {
    /// Authorized session identifier.
    pub session_id: Uuid,
    /// Whether the session is currently settled.
    pub settled: bool,
    /// Unix timestamp when the session became settled.
    pub settled_at: Option<i64>,
    /// Closed settle override or pending turn-end settle marker.
    pub settled_override: Option<AiSessionSettledOverride>,
    /// Unix timestamp when the session was last unsettled.
    pub unsettled_at: Option<i64>,
    /// Whether the session is currently pinned.
    pub pinned: bool,
    /// Unix timestamp when the session was pinned.
    pub pinned_at: Option<i64>,
    /// Deterministic UTF-8 lexicographic sort key for pinned sessions.
    ///
    /// Pinned sessions sort by bytewise UTF-8 `pin_order_key ASC`, then
    /// `pinned_at ASC`, then `session_id ASC`. Default chronological keys use a
    /// `~` prefix (`~<20-digit unix timestamp>:<session_id>`) so explicit
    /// alphanumeric/ASCII custom keys sort before default-pinned sessions.
    pub pin_order_key: Option<String>,
    /// Whether the session is currently snoozed relative to server time.
    pub snoozed: bool,
    /// Unix timestamp until which the session is snoozed, absent once elapsed
    /// or woken.
    pub snoozed_until: Option<i64>,
    /// Unix timestamp of the most recent snooze wakeup.
    pub last_snooze_wake_at: Option<i64>,
    /// Unix timestamp when the calling principal last visited/read the session.
    pub last_visited_at: Option<i64>,
    /// Unix timestamp when the calling principal explicitly marked the session
    /// unread; cleared on the next visit.
    pub marked_unread_at: Option<i64>,
    /// Whether the session currently has unread activity for the calling
    /// principal or was explicitly marked unread.
    pub unread: bool,
    /// Latest triage or visit update timestamp in Unix seconds, if any state
    /// has been recorded for the calling principal.
    pub updated_at: Option<i64>,
}

/// Lightweight per-principal visit and unread state for one authorized session.
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionVisitView {
    /// Authorized session identifier.
    pub session_id: Uuid,
    /// Unix timestamp when the calling principal last visited/read the session.
    pub last_visited_at: Option<i64>,
    /// Unix timestamp when the calling principal explicitly marked the session
    /// unread; cleared on the next visit.
    pub marked_unread_at: Option<i64>,
    /// Whether the session is currently unread for the calling principal.
    pub unread: bool,
    /// Last visit-row update timestamp in Unix seconds.
    pub updated_at: i64,
}

/// Paired session shell and calling principal's triage state.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionTriageEntry {
    /// Current session shell.
    pub session: AiSessionView,
    /// Calling principal's triage and visit/unread state.
    pub triage: AiSessionTriageView,
}

/// Bounded page returned by [`AiSessionTriageService::list_triage_sessions`].
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionTriagePage {
    /// Matching visible sessions paired with the calling principal's triage and
    /// visit state, sorted deterministically with pinned sessions first.
    pub entries: Vec<AiSessionTriageEntry>,
    /// Whether additional matching sessions exist beyond the requested `limit`
    /// within the scanned candidate set. There is no continuation cursor:
    /// `limit` is at most 200, so a caller needing more matching sessions must
    /// narrow the filter.
    pub has_more: bool,
    /// Whether the underlying scan reached the configured scan bound
    /// (`AiSessionTriageLimits::maximum_list_scan_sessions`), meaning older
    /// unpinned/unsnoozed sessions outside the recent activity window (such as
    /// older unread sessions) or additional triage rows beyond the scan bound
    /// were not examined. It is computed before the access-policy permission
    /// filter and, for triage-row scans, before the archived-session filter, so
    /// it can be `true` even when `entries` is empty. It reflects only the
    /// count of the calling principal's own sessions and triage rows.
    pub scan_truncated: bool,
}
