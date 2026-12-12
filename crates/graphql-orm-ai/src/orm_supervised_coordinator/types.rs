//! Core public configuration, wait, checkpoint-batch, and outcome types for
//! the sequential supervised coordinator.

use time::Duration;
use uuid::Uuid;

use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentLoopLimits,
    AiAgentRecoveryPhase, AiApprovalId, AiError, AiRequestedConsequentialToolCall, AiRunLease,
    AiToolCallId,
};

/// Deployment bounds for the sequential supervised coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiSupervisedAgentCoordinatorLimits {
    pub(super) loop_limits: AiAgentLoopLimits,
    pub(super) heartbeat_interval: Duration,
    pub(super) approval_ttl: Duration,
    pub(super) recent_mfa_required: bool,
}

impl AiSupervisedAgentCoordinatorLimits {
    /// Creates supervised coordinator limits.
    ///
    /// The heartbeat interval must remain comfortably below the run-service
    /// lease TTL. Approval TTL is measured from durable staging, not provider
    /// planning time.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless heartbeat is positive
    /// and at most five minutes and approval TTL is positive and at most one
    /// day.
    pub fn new(
        loop_limits: AiAgentLoopLimits,
        heartbeat_interval: Duration,
        approval_ttl: Duration,
        recent_mfa_required: bool,
    ) -> Result<Self, AiError> {
        if !heartbeat_interval.is_positive()
            || heartbeat_interval > Duration::minutes(5)
            || !approval_ttl.is_positive()
            || approval_ttl > Duration::days(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid supervised coordinator limits".to_owned(),
            ));
        }
        Ok(Self {
            loop_limits,
            heartbeat_interval,
            approval_ttl,
            recent_mfa_required,
        })
    }
}

/// Durable wait created for one provider-requested supervised mutation.
#[derive(Clone, Debug)]
pub struct AiSupervisedApprovalWait {
    pub(super) approval_id: AiApprovalId,
    pub(super) tool_call_id: AiToolCallId,
    pub(super) lease: AiRunLease,
}

impl AiSupervisedApprovalWait {
    pub(super) fn from_requested(requested: AiRequestedConsequentialToolCall) -> Self {
        Self {
            approval_id: requested.approval_id(),
            tool_call_id: requested.tool_call_id(),
            lease: requested.into_lease(),
        }
    }

    /// Exact pending approval.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Exact staged consequential tool call.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Durable waiting lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }
}

/// Exact classified-mutation checkpoint selected from durable checkpoint
/// metadata before protected state is opened.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AiAdoptedClassifiedMutationBatch {
    /// One approved one-shot mutation result.
    Supervised(AiAdoptedSupervisedToolBatch),
    /// One explicitly automatic mutation result.
    Automatic(AiAdoptedAutomaticMutationBatch),
    /// One bounded replayable-subscription result. The next provider turn
    /// remains subject to the same classified mutation policy as every other
    /// supervised-coordinator turn.
    Subscription(crate::AiAdoptedReadOnlyToolBatch),
}

/// Durable result of one supervised coordinator invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSupervisedAgentRunOutcome {
    /// Final assistant output and terminal run completion are durable.
    Completed {
        /// Persisted assistant message.
        message_id: Uuid,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Completed/requested application-tool count.
        total_tool_calls: u32,
    },
    /// One exact mutation is durably waiting for a human decision.
    WaitingApproval {
        /// Pending approval.
        approval_id: AiApprovalId,
        /// Staged consequential tool call.
        tool_call_id: AiToolCallId,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Requested application-tool count.
        total_tool_calls: u32,
    },
    /// A proof/configuration failure was durably classified as safe failure.
    Failed {
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Completed/requested application-tool count.
        total_tool_calls: u32,
    },
    /// The owner cancellation fence won and no later provider continuation
    /// was admitted.
    Cancelled {
        /// Accepted provider-turn count before cancellation.
        provider_turns: u32,
        /// Completed/requested application-tool count before cancellation.
        total_tool_calls: u32,
    },
    /// An external boundary was durably closed for privileged recovery.
    RecoveryRequired {
        /// Ambiguous phase.
        phase: AiAgentRecoveryPhase,
        /// Accepted provider-turn count.
        provider_turns: u32,
        /// Completed/requested application-tool count.
        total_tool_calls: u32,
    },
}
