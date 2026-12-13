//! Row, terminal-state, cleanup-eligibility, policy, and scope validation for
//! ORM session retention.

mod attachment_artifacts;
mod attachments;
mod checkpoint_attempt;
mod execution;
mod policy;
mod session;

pub(crate) use attachment_artifacts::validate_attachment_artifact;
pub(super) use attachment_artifacts::{
    attachment_artifact_cleanup_pending, attachment_artifact_ready_for_metadata_delete,
};
pub(super) use attachments::{attachment_cleanup_pending, attachment_ready_for_metadata_delete};
pub(crate) use attachments::{attachment_retention_cleanup_pending, validate_attachment};
pub(super) use checkpoint_attempt::{RunFence, checkpoint_fits_attempt, stamped_by_end_of_attempt};
#[cfg(all(test, feature = "sqlite"))]
pub(super) use execution::tool_call_result_required;
pub(super) use execution::{
    approval_state_is_terminal, run_owner_matches_session, run_state_is_retention_closed,
    tool_approval_states_match, tool_call_result_shape_valid, tool_call_state_is_terminal,
    validate_approval, validate_tool_call, validate_tool_step,
};
pub(crate) use policy::{session_scope, valid_policy};
pub(crate) use session::validate_session;
pub(super) use session::{
    proposal_state_is_terminal, validate_cursor, validate_message, validate_proposal,
    validate_proposal_item,
};
