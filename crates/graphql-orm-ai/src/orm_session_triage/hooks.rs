//! Transactional session-triage lifecycle hooks and active-run status queries.

mod active_runs;
mod run_terminal;
mod session_lifecycle;
mod user_attention;

pub(super) use active_runs::{SessionActiveRunStatus, session_active_run_status};
pub(crate) use run_terminal::on_run_terminal;
pub(crate) use session_lifecycle::on_session_archived;
pub(crate) use user_attention::{on_pending_approval, on_user_input_queued};
