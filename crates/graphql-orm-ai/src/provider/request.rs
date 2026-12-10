//! Provider-neutral model request types, validation, and egress sizing.

mod egress;
mod stateless;
mod types;
mod validation;

pub(crate) use egress::tool_result_egress_bytes;
pub(super) use egress::tool_result_values;
pub use types::{
    ModelContinuation, ModelContinuationMode, ModelConversationMessage, ModelConversationToolCall,
    ModelInputBlock, ModelRequest,
};
pub(super) use validation::valid_provider_reference;
pub(crate) use validation::{native_approved_outcome_hash, valid_web_domain};
