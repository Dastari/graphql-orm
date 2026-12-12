//! Claim-failure kinds, and the in-memory cooldown for repeat warnings.

use uuid::Uuid;

use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;

const REPEAT_FAILURE_WARN_COOLDOWN_SECONDS: i64 = 60;
const MAXIMUM_TRACKED_FAILURE_STATES: usize = 1_024;

/// The two ways a claim attempt can fail.
///
/// [`Self::audit_bit`] is persisted in `claim_failure_kinds`, so a bit must
/// never be reused for another kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClaimFailureKind {
    /// The attempt failed before the waiter was judged invalid.
    Claim,
    /// The waiter was judged invalid but could not be quarantined.
    Quarantine,
}

impl ClaimFailureKind {
    pub(super) const fn audit_bit(self) -> i64 {
        match self {
            Self::Claim => 1 << 0,
            Self::Quarantine => 1 << 1,
        }
    }

    pub(super) const fn audit_action(self) -> &'static str {
        match self {
            Self::Claim => "ai.subscription_wait.claim_candidate_failed",
            Self::Quarantine => "ai.subscription_wait.claim_quarantine_failed",
        }
    }

    pub(super) const fn reason_code(self) -> &'static str {
        match self {
            Self::Claim => "subscription_wait_claim_failed",
            Self::Quarantine => "subscription_wait_quarantine_failed",
        }
    }

    pub(super) const fn tracing_code(self) -> &'static str {
        match self {
            Self::Claim => "subscription_wait_claim_candidate_skipped",
            Self::Quarantine => "subscription_wait_quarantine_failed",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::orm_subscription_waits) struct WaiterFailureState {
    pub(in crate::orm_subscription_waits) last_warned_at: i64,
}

impl OrmAiSubscriptionWaitService {
    pub(in crate::orm_subscription_waits) fn record_failure_warning(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
    ) {
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.last_warned_at = now_unix;
            return;
        }
        if guard.len() >= MAXIMUM_TRACKED_FAILURE_STATES
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, state)| state.last_warned_at)
                .map(|(id, _)| *id)
        {
            guard.remove(&oldest_id);
        }
        guard.insert(
            waiter_id,
            WaiterFailureState {
                last_warned_at: now_unix,
            },
        );
    }

    pub(in crate::orm_subscription_waits) fn should_warn_repeat_failure(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
        previous_rotation_stamp: Option<i64>,
    ) -> bool {
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            if now_unix.saturating_sub(state.last_warned_at) >= REPEAT_FAILURE_WARN_COOLDOWN_SECONDS
            {
                state.last_warned_at = now_unix;
                return true;
            }
            return false;
        }
        let should_warn = previous_rotation_stamp.is_none_or(|previous| {
            now_unix.saturating_sub(previous) >= REPEAT_FAILURE_WARN_COOLDOWN_SECONDS
        });
        if guard.len() >= MAXIMUM_TRACKED_FAILURE_STATES
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, state)| state.last_warned_at)
                .map(|(id, _)| *id)
        {
            guard.remove(&oldest_id);
        }
        let anchor = if should_warn {
            now_unix
        } else {
            previous_rotation_stamp.unwrap_or(now_unix)
        };
        guard.insert(
            waiter_id,
            WaiterFailureState {
                last_warned_at: anchor,
            },
        );
        should_warn
    }

    pub(in crate::orm_subscription_waits) fn clear_failure_episode(&self, waiter_id: Uuid) {
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&waiter_id);
    }
}
