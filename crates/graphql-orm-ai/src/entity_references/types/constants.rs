//! Core entity-reference constants and hard limits.

/// Fixed bytes the egress estimator reserves for every entity-reference
/// block, on top of the block's own reservation, for the envelope a resolved
/// reference or the unavailable marker adds around the data.
pub const AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES: u64 = 512;
/// Largest per-block reservation the estimator honours.
pub(in crate::entity_references) const MAXIMUM_BLOCK_RESERVED_BYTES: u64 = 1024 * 1024;

/// Longest time a local-process provider registration may allow between the
/// resolution of a dispatch's entity references and the moment the one write
/// that delivers them to the process may begin.
pub const AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE: std::time::Duration =
    std::time::Duration::from_secs(60);

/// Message-block kind of a stored entity-reference handle.
pub const AI_ENTITY_REFERENCE_BLOCK_KIND: &str = "entity_reference";
/// Provenance tag carried by every resolved reference.
pub const AI_ENTITY_REFERENCE_PROVENANCE: &str = "server_resolved_entity_reference";

/// `type` member of every entity-reference model-input envelope.
///
/// The value is reserved. A JSON input block whose `type` is this value is
/// treated as an entity reference wherever provider input is stored, hashed
/// or replayed, and is reduced to its handle there.
pub const AI_ENTITY_REFERENCE_MODEL_BLOCK_TYPE: &str = "entity_reference";

/// Hard ceiling on references per message, whatever a registry configures.
pub(crate) const MAXIMUM_ENTITY_REFERENCES: usize = 64;
pub(in crate::entity_references) const MAXIMUM_KIND_BYTES: usize = 64;
pub(in crate::entity_references) const MAXIMUM_REGISTERED_KINDS: usize = 256;

/// Most blocks one user message can hold: its text plus every reference.
pub(crate) const MAXIMUM_USER_MESSAGE_BLOCKS: i64 = MAXIMUM_ENTITY_REFERENCES as i64 + 1;
