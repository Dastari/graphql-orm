//! Per-principal session triage and lightweight visit/unread tracking contracts.
//!
//! Triage state (settle/unsettle, pin, snooze) and visit/unread cursors are
//! stored independently from [`crate::AiSessionView`] so existing session
//! shells stay backwards-compatible, and marking a session visited or unread
//! never bumps conversation timestamps, appends session events, or contends
//! with concurrent runs.

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, InputObject, SimpleObject};
use async_trait::async_trait;
use uuid::Uuid;

use crate::{AiError, AiSessionId, AiSessionView};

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

/// Bounded filter for [`AiSessionTriageService::list_triage_sessions`].
#[derive(Clone, Debug, Default, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionTriageFilterInput {
    /// Optional settled filter (`true` = settled only, `false` = unsettled only).
    pub settled: Option<bool>,
    /// Optional pinned filter (`true` = pinned only, `false` = unpinned only).
    pub pinned: Option<bool>,
    /// Optional currently-snoozed filter (`true` = snoozed only, `false` = active/woken only).
    pub snoozed: Option<bool>,
    /// Optional unread filter for the calling principal.
    pub unread: Option<bool>,
    /// Whether to include archived sessions in addition to active ones. Defaults
    /// to `false`.
    pub include_archived: Option<bool>,
}

/// Input to settle an authorized active session.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SettleAiSessionInput {
    /// Target session identifier.
    pub session_id: Uuid,
}

/// Input to unsettle an authorized active session.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UnsettleAiSessionInput {
    /// Target session identifier.
    pub session_id: Uuid,
}

/// Input to pin an authorized active session with an optional deterministic sort key.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct PinAiSessionInput {
    /// Target session identifier.
    pub session_id: Uuid,
    /// Optional UTF-8 lexicographic sort key for pinned sessions (at most 128
    /// UTF-8 bytes, no control characters).
    ///
    /// Pinned sessions sort by bytewise UTF-8 `pin_order_key ASC`, then
    /// `pinned_at ASC`, then `session_id ASC`. When omitted, preserves an
    /// existing pin key or assigns a deterministic `~`-prefixed chronological
    /// key (`~<20-digit unix timestamp>:<session_id>`) so explicit ASCII
    /// alphanumeric keys (such as `"01"`, `"a"`, or `"high"`) sort before
    /// default-pinned sessions while default-pinned sessions sort
    /// chronologically after them.
    pub pin_order_key: Option<String>,
}

/// Input to unpin an authorized active session.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UnpinAiSessionInput {
    /// Target session identifier.
    pub session_id: Uuid,
}

/// Input to snooze an authorized active session until a future Unix timestamp.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SnoozeAiSessionInput {
    /// Target session identifier.
    pub session_id: Uuid,
    /// Future Unix timestamp in seconds when the session should wake back up.
    pub snoozed_until: i64,
}

/// Input to wake a snoozed active session early.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UnsnoozeAiSessionInput {
    /// Target session identifier.
    pub session_id: Uuid,
}

/// Input to record a lightweight per-principal visit/read cursor.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct MarkAiSessionVisitedInput {
    /// Target session identifier.
    pub session_id: Uuid,
    /// Optional Unix timestamp in seconds for the visit. When omitted, uses the
    /// current server time.
    pub visited_at: Option<i64>,
}

/// Input to explicitly mark a visible session unread for the calling principal.
#[derive(Clone, Debug, PartialEq, Eq, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct MarkAiSessionUnreadInput {
    /// Target session identifier.
    pub session_id: Uuid,
}

/// Bounded outcome of one host-scheduled snooze wakeup pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiSessionSnoozeWakeupReport {
    /// Snoozed triage rows inspected within the configured pass bound.
    pub candidates_scanned: u32,
    /// Active sessions whose snooze elapsed and emitted an inbox wakeup.
    pub sessions_woken: u32,
    /// Non-active (archived, deleted, or orphaned) triage rows whose stale
    /// snooze timestamp was cleared without emitting an inbox wakeup.
    pub sessions_cleared_inactive: u32,
    /// Rows skipped because a concurrent CAS update won.
    pub sessions_conflicted: u32,
}

/// Per-principal session triage and visit/unread backend.
///
/// Implementations must derive caller identity strictly from `principal`,
/// enforce host `AiAccessPolicy` and ownership/scope boundaries before reading
/// or mutating state, and refuse delegated/sessionless credentials. A caller
/// may only read or mutate their own triage and visit records for sessions
/// currently accessible to them.
#[async_trait]
pub trait AiSessionTriageService: Send + Sync {
    /// Returns the calling principal's triage and visit state for one visible
    /// session, or `None` when the session is not visible to the caller.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] when host policy denies read access, or a safe
    /// persistence error.
    async fn session_triage(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionTriageView>, AiError>;

    /// Returns the calling principal's triage and visit state for up to 200
    /// distinct sessions in submission order, identically omitting nonexistent,
    /// non-owned, deleted, and policy-denied sessions so one denied ID never
    /// fails the batch and callers cannot distinguish denied IDs from
    /// nonexistent ones.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for more than 200 or duplicate IDs,
    /// [`AiError::ReauthorizationFailed`] for a delegated credential, or a safe
    /// persistence error.
    async fn sessions_triage(
        &self,
        principal: &AuthPrincipal,
        session_ids: Vec<AiSessionId>,
    ) -> Result<Vec<AiSessionTriageView>, AiError>;

    /// Lists visible sessions paired with the calling principal's triage and
    /// visit state, filtered by `filter` and sorted deterministically with
    /// pinned sessions first (`pin_order_key ASC`, `pinned_at ASC`, `id ASC`)
    /// followed by unpinned sessions (`last_activity_at DESC`, `id DESC`).
    ///
    /// Pinned (`filter.pinned == Some(true)`), snoozed
    /// (`filter.snoozed == Some(true)`), and settled
    /// (`filter.settled == Some(true)`) filters drive directly from the
    /// principal's triage rows under the same access policy, and unfiltered or
    /// other queries always merge the caller's pinned and currently-snoozed
    /// triage rows into the candidate set so old pinned or snoozed sessions
    /// outside the recent-activity window are still included.
    ///
    /// Queries that can match sessions without triage rows (such as unfiltered
    /// or `unread` filters) scan at most
    /// [`crate::AiSessionTriageLimits::maximum_list_scan_sessions`] (default
    /// `500`) most recently active owned sessions in `(last_activity_at DESC,
    /// id DESC)` keyset order and set [`AiSessionTriagePage::scan_truncated`]
    /// whenever the session or triage-row scan reaches that bound.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an out-of-range limit (`1..=200`),
    /// [`AiError::ReauthorizationFailed`] for a delegated credential, or a safe
    /// persistence error.
    async fn list_triage_sessions(
        &self,
        principal: &AuthPrincipal,
        filter: AiSessionTriageFilterInput,
        limit: i64,
    ) -> Result<AiSessionTriagePage, AiError>;

    /// Settles an active session, or marks `PendingTurnEnd` when an active run
    /// is still executing. Refuses sessions waiting on approval or reauth.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, [`AiError::Conflict`] when the session is not
    /// active or has a pending approval/reauth wait, or a safe persistence
    /// error.
    async fn settle_session(
        &self,
        principal: &AuthPrincipal,
        input: SettleAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError>;

    /// Unsettles an active session and clears any pending turn-end settle.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, [`AiError::Conflict`] when the session is not
    /// active, or a safe persistence error.
    async fn unsettle_session(
        &self,
        principal: &AuthPrincipal,
        input: UnsettleAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError>;

    /// Pins an active session with an explicit or deterministic sort key.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an invalid `pin_order_key`,
    /// [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, [`AiError::Conflict`] when the session is not
    /// active, or a safe persistence error.
    async fn pin_session(
        &self,
        principal: &AuthPrincipal,
        input: PinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError>;

    /// Unpins an active session.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, [`AiError::Conflict`] when the session is not
    /// active, or a safe persistence error.
    async fn unpin_session(
        &self,
        principal: &AuthPrincipal,
        input: UnpinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError>;

    /// Snoozes an active session until a bounded future Unix timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when `snoozed_until` is not in the
    /// future or exceeds the configured snooze horizon,
    /// [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, [`AiError::Conflict`] when the session is not
    /// active, or a safe persistence error.
    async fn snooze_session(
        &self,
        principal: &AuthPrincipal,
        input: SnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError>;

    /// Wakes a snoozed active session immediately and records an inbox wakeup.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, [`AiError::Conflict`] when the session is not
    /// active, or a safe persistence error.
    async fn unsnooze_session(
        &self,
        principal: &AuthPrincipal,
        input: UnsnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError>;

    /// Records the calling principal's lightweight visit/read timestamp without
    /// modifying conversation timestamps or durable session events.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a negative or far-future
    /// `visited_at`, [`AiError::ReauthorizationFailed`] for a delegated
    /// credential, [`AiError::Forbidden`] on policy denial,
    /// [`AiError::NotFound`] when the session is not visible, or a safe
    /// persistence error.
    async fn mark_session_visited(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionVisitedInput,
    ) -> Result<AiSessionVisitView, AiError>;

    /// Explicitly marks a visible session unread for the calling principal
    /// without modifying conversation timestamps or durable session events.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] for a delegated credential,
    /// [`AiError::Forbidden`] on policy denial, [`AiError::NotFound`] when the
    /// session is not visible, or a safe persistence error.
    async fn mark_session_unread(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionUnreadInput,
    ) -> Result<AiSessionVisitView, AiError>;
}

/// Host-scheduled worker contract that wakes sessions whose `snoozed_until`
/// timestamp has elapsed and emits durable principal-inbox wakeups.
///
/// This is deliberately not a user GraphQL operation.
#[async_trait]
pub trait AiSessionSnoozeWakeupService: Send + Sync {
    /// Performs one bounded snooze-wakeup sweep.
    ///
    /// # Errors
    ///
    /// Returns a safe persistence error if the bounded sweep cannot execute.
    async fn wake_expired_snoozes(&self) -> Result<AiSessionSnoozeWakeupReport, AiError>;
}
