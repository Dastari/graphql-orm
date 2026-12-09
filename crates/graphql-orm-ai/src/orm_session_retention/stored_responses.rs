//! Ledger of provider-retained responses and their deletion after session
//! retention.
//!
//! A response the provider retains (`store_responses = true`) is recorded in
//! the same transaction that first persists its identifier for a run. Session
//! retention releases a deleting session's rows once the purge cutoff has
//! passed, and the session shell is finalized only after every row was
//! released. The cleanup pass then deletes each released response through
//! the host-installed deletion boundary: intent and attempt count are
//! committed before any request, only confirmed absence removes a row, and
//! the bounded attempts end in the terminal `cleanup_unconfirmed` state.

mod claim;
mod cleanup;
mod ledger;
mod release;
mod settle;
mod state;

pub(crate) use ledger::record_retained_provider_response;
pub(super) use ledger::session_has_retained_responses;
pub(super) use state::RETAINED;
