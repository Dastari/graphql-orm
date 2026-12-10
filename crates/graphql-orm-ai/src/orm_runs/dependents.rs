//! Terminal dependent cleanup, quarantine, and committed-row dispatch evidence predicates.

mod approvals;
mod candidates;
mod close;
mod dispatch;
mod quarantine;

pub(crate) use approvals::expire_open_approvals_of_run;
pub(super) use approvals::expire_unclaimable_approval;
pub(crate) use candidates::abandon_native_approval_candidates;
pub(crate) use close::close_run_dependents;
pub(crate) use dispatch::{
    run_consequential_tool_dispatch_possible, run_produced_assistant_output,
    run_provider_dispatch_possible,
};
pub(super) use quarantine::quarantine_unclaimable_run;
