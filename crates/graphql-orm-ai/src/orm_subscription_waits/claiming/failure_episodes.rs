//! In-memory failure episodes: audit transitions and warning cooldown.

use uuid::Uuid;

use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;

const REPEAT_FAILURE_WARN_COOLDOWN_SECONDS: i64 = 60;
const MAXIMUM_TRACKED_FAILURE_STATES: usize = 1_024;
const FAILURE_KIND_CLAIM_FAILED: u8 = 1 << 0;
const FAILURE_KIND_QUARANTINE_FAILED: u8 = 1 << 1;
const FAILURE_KIND_OTHER: u8 = 1 << 2;

fn failure_kind_bit(audit_action: &'static str) -> u8 {
    match audit_action {
        "ai.subscription_wait.claim_candidate_failed" => FAILURE_KIND_CLAIM_FAILED,
        "ai.subscription_wait.claim_quarantine_failed" => FAILURE_KIND_QUARANTINE_FAILED,
        _ => FAILURE_KIND_OTHER,
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::orm_subscription_waits) struct WaiterFailureState {
    pub(in crate::orm_subscription_waits) last_warned_at: i64,
    audited_kinds: u8,
}

impl OrmAiSubscriptionWaitService {
    pub(in crate::orm_subscription_waits) fn failure_kind_changed(
        &self,
        waiter_id: Uuid,
        audit_action: &'static str,
    ) -> bool {
        let bit = failure_kind_bit(audit_action);
        let guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&waiter_id)
            .is_some_and(|state| state.audited_kinds & bit == 0)
    }

    pub(in crate::orm_subscription_waits) fn record_failure_warning(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
        audit_action: &'static str,
    ) {
        let bit = failure_kind_bit(audit_action);
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.last_warned_at = now_unix;
            state.audited_kinds |= bit;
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
                audited_kinds: bit,
            },
        );
    }

    pub(in crate::orm_subscription_waits) fn should_warn_repeat_failure(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
        previous_rotation_stamp: Option<i64>,
        audit_action: &'static str,
    ) -> bool {
        let bit = failure_kind_bit(audit_action);
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.audited_kinds |= bit;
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
                audited_kinds: bit,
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
