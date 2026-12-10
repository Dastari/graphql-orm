use async_graphql::InputObject;
use uuid::Uuid;

#[cfg(doc)]
use super::AiSessionTriageService;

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
