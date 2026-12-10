//! Provider-session record validation, claim fencing checks, and view projections.

mod claims;
mod projections;
mod query;
mod record;

pub(super) use claims::{
    validate_active_claim, validate_claim_record_without_run, validate_cleanup_claim,
};
pub(super) use projections::{
    binding_view, claim_from_record, cleanup_claim_from_record, descriptor_from_record,
    record_scope_from_binding,
};
pub(super) use query::load_single_session_binding;
pub(super) use record::{ai_error_to_orm, validate_binding_record, validate_reason_code};
