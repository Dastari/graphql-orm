use serde::{Deserialize, Serialize};

/// Durable agent-run state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRunState {
    /// Eligible for a worker claim.
    Queued,
    /// Claimed but provider work has not started.
    Leased,
    /// Provider/orchestration work is active.
    Running,
    /// Waiting for an argument-bound approval.
    WaitingApproval,
    /// Waiting for an application/internal tool result or for one claimed
    /// approval to be freshly consumed.
    WaitingTool,
    /// Waiting for the principal to reauthenticate.
    WaitingReauth,
    /// Waiting for an exactly bound provider background response. This state
    /// has no active worker lease and can only be advanced by reconciliation.
    WaitingProvider,
    /// Waiting for one bounded replay-then-live subscription observation.
    /// This state has no run/coordinator/provider lease; the separately
    /// fenced waiter worker may atomically queue one exact continuation.
    WaitingSubscription,
    /// Eligible after a retry deadline.
    RetryScheduled,
    /// Restore/crash left an uncertain side effect requiring review.
    RecoveryRequired,
    /// Successful terminal state.
    Completed,
    /// Failed terminal state.
    Failed,
    /// Cancelled terminal state.
    Cancelled,
}

/// Canonical owner-visible event emitted when an authoritative run leaves the
/// active worker lifecycle.
///
/// `RecoveryRequired` is included even though it is not a safely deletable
/// terminal state: it closes ordinary worker execution and requires explicit
/// operator reconciliation. This value describes durable UI/replay metadata
/// only. It grants no run mutation, retry, provider, tool, or resource
/// authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiRunTerminalEvent {
    /// The run completed successfully.
    Completed,
    /// The run failed with a redacted server-owned classification.
    Failed,
    /// The run was cancelled.
    Cancelled,
    /// The run stopped because an external effect could not be proven safe.
    RecoveryRequired,
}

impl AiRunTerminalEvent {
    /// Maps a durable run state to its owner-visible closing event.
    pub const fn from_run_state(state: AiRunState) -> Option<Self> {
        match state {
            AiRunState::Completed => Some(Self::Completed),
            AiRunState::Failed => Some(Self::Failed),
            AiRunState::Cancelled => Some(Self::Cancelled),
            AiRunState::RecoveryRequired => Some(Self::RecoveryRequired),
            AiRunState::Queued
            | AiRunState::Leased
            | AiRunState::Running
            | AiRunState::WaitingApproval
            | AiRunState::WaitingTool
            | AiRunState::WaitingReauth
            | AiRunState::WaitingProvider
            | AiRunState::WaitingSubscription
            | AiRunState::RetryScheduled => None,
        }
    }

    /// Maps one canonical terminal event type back to its closed value.
    pub const fn from_event_type(event_type: &str) -> Option<Self> {
        match event_type.as_bytes() {
            b"run_completed" => Some(Self::Completed),
            b"run_failed" => Some(Self::Failed),
            b"run_cancelled" => Some(Self::Cancelled),
            b"run_recovery_required" => Some(Self::RecoveryRequired),
            _ => None,
        }
    }

    /// Stable owner-visible durable event name.
    pub const fn event_type(self) -> &'static str {
        match self {
            Self::Completed => "run_completed",
            Self::Failed => "run_failed",
            Self::Cancelled => "run_cancelled",
            Self::RecoveryRequired => "run_recovery_required",
        }
    }

    /// Exact durable run state represented by this event.
    pub const fn run_state(self) -> AiRunState {
        match self {
            Self::Completed => AiRunState::Completed,
            Self::Failed => AiRunState::Failed,
            Self::Cancelled => AiRunState::Cancelled,
            Self::RecoveryRequired => AiRunState::RecoveryRequired,
        }
    }
}

impl AiRunState {
    /// Stable durable storage value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Leased => "leased",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingTool => "waiting_tool",
            Self::WaitingReauth => "waiting_reauth",
            Self::WaitingProvider => "waiting_provider",
            Self::WaitingSubscription => "waiting_subscription",
            Self::RetryScheduled => "retry_scheduled",
            Self::RecoveryRequired => "recovery_required",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub(crate) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "leased" => Some(Self::Leased),
            "running" => Some(Self::Running),
            "waiting_approval" => Some(Self::WaitingApproval),
            "waiting_tool" => Some(Self::WaitingTool),
            "waiting_reauth" => Some(Self::WaitingReauth),
            "waiting_provider" => Some(Self::WaitingProvider),
            "waiting_subscription" => Some(Self::WaitingSubscription),
            "retry_scheduled" => Some(Self::RetryScheduled),
            "recovery_required" => Some(Self::RecoveryRequired),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Returns whether no further worker transition is allowed.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Returns whether a worker may perform the transition.
    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Queued | Self::RetryScheduled => matches!(next, Self::Leased | Self::Cancelled),
            Self::Leased => matches!(next, Self::Running | Self::Cancelled | Self::Failed),
            Self::Running => matches!(
                next,
                Self::WaitingApproval
                    | Self::WaitingTool
                    | Self::WaitingReauth
                    | Self::WaitingProvider
                    | Self::WaitingSubscription
                    | Self::RetryScheduled
                    | Self::Completed
                    | Self::Failed
                    | Self::Cancelled
                    | Self::RecoveryRequired
            ),
            Self::WaitingApproval => matches!(
                next,
                Self::Running
                    | Self::WaitingTool
                    | Self::WaitingReauth
                    | Self::Cancelled
                    | Self::Failed
                    | Self::RecoveryRequired
            ),
            Self::WaitingTool => matches!(
                next,
                Self::Running
                    | Self::RetryScheduled
                    | Self::Cancelled
                    | Self::Failed
                    | Self::RecoveryRequired
            ),
            Self::WaitingReauth => matches!(
                next,
                Self::Queued | Self::Cancelled | Self::Failed | Self::RecoveryRequired
            ),
            Self::WaitingProvider => matches!(next, Self::Cancelled),
            Self::WaitingSubscription => matches!(
                next,
                Self::Queued | Self::Cancelled | Self::Failed | Self::RecoveryRequired
            ),
            Self::RecoveryRequired | Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }
}
