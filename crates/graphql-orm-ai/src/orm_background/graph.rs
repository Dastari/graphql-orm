//! Shared durable claim-graph loading, state validation, and recovery closure helpers.

mod claim_graph;
mod defect;
mod identity;
mod recovery;
mod validation;

pub(super) use claim_graph::{
    BackgroundClaimGraph, claim_from_records, claim_scope, load_background_claim_graph,
    validate_claim_graph,
};
pub(super) use defect::{is_submission_invalid, submission_invalid};
pub(super) use identity::{
    background_status_value, exact_background_state, submission_identity_from_parts,
    valid_provider_status, valid_response_id,
};
pub(super) use recovery::close_background_recovery;
pub(super) use validation::{
    validate_active_reconciliation_record, validate_claimable_submission,
    validate_current_reconciliation_claim, validate_expired_submission,
    validate_released_reconciliation_record,
};
