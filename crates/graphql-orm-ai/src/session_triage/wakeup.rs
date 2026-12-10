use async_trait::async_trait;

use crate::AiError;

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
