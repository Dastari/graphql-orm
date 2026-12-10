//! Closed mapping from persisted run state to session activity state.

use crate::AiSessionActivityState;

pub(crate) fn activity_state(state: &str) -> Option<AiSessionActivityState> {
    use crate::AiRunState::*;
    use AiSessionActivityState::*;
    match crate::AiRunState::from_persisted(state)? {
        Queued | Leased | Running | WaitingTool | WaitingProvider | WaitingSubscription
        | RetryScheduled => Some(Working),
        WaitingApproval | WaitingReauth => Some(Prompt),
        Completed => Some(Done),
        Failed | Cancelled | RecoveryRequired => Some(Error),
    }
}
