//! Coordinator limits, recovery phases, and durable run outcomes.

use time::Duration;
use uuid::Uuid;

use crate::{AiAgentLoopLimits, AiError};

/// Deployment-owned bounds for a top-level read-only agent attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiReadOnlyAgentCoordinatorLimits {
    pub(super) loop_limits: AiAgentLoopLimits,
    pub(super) heartbeat_interval: Duration,
}

impl AiReadOnlyAgentCoordinatorLimits {
    /// Creates coordinator limits.
    ///
    /// The heartbeat interval must also be comfortably shorter than the lease
    /// TTL configured on the concrete run service. Keeping that relationship
    /// deployment-owned avoids silently changing durable lease policy here.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the heartbeat interval
    /// is positive and no longer than five minutes.
    pub fn new(
        loop_limits: AiAgentLoopLimits,
        heartbeat_interval: Duration,
    ) -> Result<Self, AiError> {
        if !heartbeat_interval.is_positive() || heartbeat_interval > Duration::minutes(5) {
            return Err(AiError::InvalidConfiguration(
                "invalid agent coordinator heartbeat interval".to_owned(),
            ));
        }
        Ok(Self {
            loop_limits,
            heartbeat_interval,
        })
    }
}

/// External phase whose incomplete durable handoff requires reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiAgentRecoveryPhase {
    /// A provider request or completed provider result could not be handed to
    /// the next exact durable phase.
    ProviderTurn,
    /// A protected application-tool call could have crossed resolver execution.
    ApplicationTool,
    /// Final provider output could not be proven persisted and finalized.
    ProviderOutput,
}

/// Durable result of one coordinator-owned claimed attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiReadOnlyAgentRunOutcome {
    /// Final assistant output was persisted and the run committed `Completed`.
    Completed {
        /// Persisted assistant message identifier.
        message_id: Uuid,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Durably resolved application-tool call count.
        total_tool_calls: u32,
    },
    /// A proof/configuration failure was durably classified as safe failure.
    Failed {
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Durably resolved application-tool call count.
        total_tool_calls: u32,
    },
    /// The owner cancellation fence won and no later tool, output, or
    /// continuation was persisted.
    Cancelled {
        /// Accepted provider-turn count before cancellation.
        provider_turns: u32,
        /// Durably resolved application-tool call count before cancellation.
        total_tool_calls: u32,
    },
    /// An external boundary remained ambiguous and the run was durably closed
    /// for privileged reconciliation instead of being replayed.
    RecoveryRequired {
        /// Phase whose completion could not be proven.
        phase: AiAgentRecoveryPhase,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Durably resolved application-tool call count.
        total_tool_calls: u32,
    },
    /// The retained provider session is cleaning up, waiting to rebind, or was
    /// refused by its provider without being used.
    ///
    /// The failed run is not terminal. The application session remains
    /// readable and a later run may continue after exact provider absence, or
    /// in the same provider session if it was not used.
    Deferred {
        /// Closed reason the provider session cannot be used yet.
        reason: AiProviderSessionDeferralReason,
        /// Bounded delay before the same run may be retried.
        retry_after: std::time::Duration,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Durably resolved application-tool call count.
        total_tool_calls: u32,
    },
}

/// Why a retained-provider turn was deferred instead of failing terminally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiProviderSessionDeferralReason {
    /// The previous cursor is quarantined and has not yet been proven absent,
    /// or the provider could not take the session's turn yet
    /// ([`ProviderError::RetainedSessionUnused`]).
    ///
    /// [`ProviderError::RetainedSessionUnused`]: crate::ProviderError::RetainedSessionUnused
    CleanupPending,
}
