use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use super::inputs::{
    AiSessionTriageFilterInput, MarkAiSessionUnreadInput, MarkAiSessionVisitedInput,
    PinAiSessionInput, SettleAiSessionInput, SnoozeAiSessionInput, UnpinAiSessionInput,
    UnsettleAiSessionInput, UnsnoozeAiSessionInput,
};
use super::views::{AiSessionTriagePage, AiSessionTriageView, AiSessionVisitView};
use crate::{AiError, AiSessionId};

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
