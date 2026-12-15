//! Durable run states and fenced worker transitions.

mod failure;
mod lease;
mod retry;
mod state;

pub use failure::{AI_RUN_FAILURE_VERSION, AiRunFailure};
pub use lease::{AiRunLeaseMachine, AiRunTransitionError};
pub use retry::{
    AiRunRetryAdmission, AiRunRetryEvidence, classify_run_retry, is_initial_planning_failure_code,
};
pub(crate) use retry::{
    CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE, is_operational_failure, log_interrupted_attempt,
    planner_failure_code,
};
pub use state::{AiRunState, AiRunTerminalEvent};
