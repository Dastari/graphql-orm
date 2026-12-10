//! Core entity-reference constants, input/notice/use types, limits, and resolver trait.

mod constants;
mod input;
mod limits;
mod outcomes;
mod resolver;

pub use constants::{
    AI_ENTITY_REFERENCE_BLOCK_KIND, AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES,
    AI_ENTITY_REFERENCE_MODEL_BLOCK_TYPE, AI_ENTITY_REFERENCE_PROVENANCE,
    AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE,
};
pub(super) use constants::{
    MAXIMUM_BLOCK_RESERVED_BYTES, MAXIMUM_KIND_BYTES, MAXIMUM_REGISTERED_KINDS,
};
pub(crate) use constants::{MAXIMUM_ENTITY_REFERENCES, MAXIMUM_USER_MESSAGE_BLOCKS};
pub use input::{
    AiEntityReferenceInput, AiEntityReferenceNotice, AiEntityReferenceNoticeCode,
    AiMessageEntityReferenceInput,
};
pub use limits::AiEntityReferenceLimits;
pub(crate) use outcomes::AiEntityReferenceOutcome;
pub use outcomes::AiEntityReferenceUse;
pub use resolver::{AiEntityReferenceResolver, AiResolvedEntityReference};
