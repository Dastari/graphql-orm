use graphql_orm::graphql::orm::{FencedLeaseState, LeaseError, LeaseProof};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::state::AiRunState;

/// Pure representation of a durable run row's state and fenced lease fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRunLeaseMachine {
    /// Current run state.
    pub state: AiRunState,
    /// Portable lease/CAS state.
    pub lease: FencedLeaseState,
}

impl AiRunLeaseMachine {
    /// Creates a queued run.
    pub fn queued(run_id: impl Into<String>, row_version: i64) -> Self {
        Self {
            state: AiRunState::Queued,
            lease: FencedLeaseState::new(run_id, row_version),
        }
    }

    /// Claims queued/retry-scheduled work and transitions it to `Leased`.
    pub fn claim(
        &mut self,
        worker_id: impl Into<String>,
        attempt_id: Uuid,
        now_ms: i64,
        lease_ttl_ms: i64,
        expected_row_version: i64,
    ) -> Result<LeaseProof, AiRunTransitionError> {
        if !matches!(self.state, AiRunState::Queued | AiRunState::RetryScheduled) {
            return Err(AiRunTransitionError::InvalidTransition {
                from: self.state,
                to: AiRunState::Leased,
            });
        }
        let proof = self.lease.claim(
            worker_id,
            attempt_id,
            now_ms,
            lease_ttl_ms,
            expected_row_version,
        )?;
        self.state = AiRunState::Leased;
        Ok(proof)
    }

    /// Applies a fenced durable state transition.
    pub fn transition(
        &mut self,
        proof: &LeaseProof,
        next: AiRunState,
        now_ms: i64,
        expected_row_version: i64,
    ) -> Result<i64, AiRunTransitionError> {
        if !self.state.can_transition_to(next) {
            return Err(AiRunTransitionError::InvalidTransition {
                from: self.state,
                to: next,
            });
        }
        let version = self
            .lease
            .commit_fenced_write(proof, now_ms, expected_row_version)?;
        self.state = next;
        Ok(version)
    }

    /// Authorizes and versions a durable event/tool/provider child append
    /// without changing run state.
    pub fn commit_child_write(
        &mut self,
        proof: &LeaseProof,
        now_ms: i64,
        expected_row_version: i64,
    ) -> Result<i64, AiRunTransitionError> {
        Ok(self
            .lease
            .commit_fenced_write(proof, now_ms, expected_row_version)?)
    }
}

/// Run transition error.
#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum AiRunTransitionError {
    /// State transition is not allowed.
    #[error("invalid AI run transition from {from:?} to {to:?}")]
    InvalidTransition {
        /// Current state.
        from: AiRunState,
        /// Requested state.
        to: AiRunState,
    },
    /// Lease/CAS/fencing validation failed.
    #[error(transparent)]
    Lease(#[from] LeaseError),
}
