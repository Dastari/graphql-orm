use crate::AiError;

/// Service-side limits enforced by [`OrmAiSessionTriageService`](super::OrmAiSessionTriageService) even when
/// callers bypass GraphQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSessionTriageLimits {
    maximum_pin_order_key_bytes: usize,
    maximum_snooze_seconds: i64,
    maximum_snooze_wakeups_per_pass: usize,
    maximum_list_scan_sessions: usize,
    maximum_visit_future_skew_seconds: i64,
}

impl AiSessionTriageLimits {
    /// Creates validated triage service limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any bound is outside its
    /// safe operating range.
    pub fn new(
        maximum_pin_order_key_bytes: usize,
        maximum_snooze_seconds: i64,
        maximum_snooze_wakeups_per_pass: usize,
        maximum_list_scan_sessions: usize,
        maximum_visit_future_skew_seconds: i64,
    ) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum_pin_order_key_bytes)
            || !(60..=5 * 365 * 24 * 60 * 60).contains(&maximum_snooze_seconds)
            || !(1..=500).contains(&maximum_snooze_wakeups_per_pass)
            || !(1..=1_000).contains(&maximum_list_scan_sessions)
            || !(0..=300).contains(&maximum_visit_future_skew_seconds)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid session triage limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_pin_order_key_bytes,
            maximum_snooze_seconds,
            maximum_snooze_wakeups_per_pass,
            maximum_list_scan_sessions,
            maximum_visit_future_skew_seconds,
        })
    }

    /// Maximum UTF-8 bytes accepted for a custom `pin_order_key`.
    pub const fn maximum_pin_order_key_bytes(self) -> usize {
        self.maximum_pin_order_key_bytes
    }

    /// Maximum snooze duration into the future in seconds.
    pub const fn maximum_snooze_seconds(self) -> i64 {
        self.maximum_snooze_seconds
    }

    /// Maximum snoozed rows examined per host wakeup pass.
    pub const fn maximum_snooze_wakeups_per_pass(self) -> usize {
        self.maximum_snooze_wakeups_per_pass
    }

    /// Maximum owned sessions scanned per filtered triage list query.
    pub const fn maximum_list_scan_sessions(self) -> usize {
        self.maximum_list_scan_sessions
    }

    /// Maximum allowed forward clock skew in seconds for caller-supplied
    /// `visited_at` timestamps.
    pub const fn maximum_visit_future_skew_seconds(self) -> i64 {
        self.maximum_visit_future_skew_seconds
    }
}

impl Default for AiSessionTriageLimits {
    fn default() -> Self {
        Self {
            maximum_pin_order_key_bytes: 128,
            maximum_snooze_seconds: 365 * 24 * 60 * 60,
            maximum_snooze_wakeups_per_pass: 100,
            maximum_list_scan_sessions: 500,
            maximum_visit_future_skew_seconds: 60,
        }
    }
}
