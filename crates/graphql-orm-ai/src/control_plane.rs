//! AI control-plane root identity and static tool document admission.
//!
//! The control-plane root set is derived from this crate's own composable
//! GraphQL roots, so a new session, approval, proposal, skill, rule, budget,
//! configuration, attachment, usage, or subscription root is denied to tools
//! the moment it is added to a root type. Matching ignores ASCII case and
//! underscores so every configured GraphQL field case is covered.

mod admission;
mod derivation;
mod roots;

#[cfg(test)]
mod tests;

pub(crate) use admission::{document_has_exact_operation, document_invokes_control_plane};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use roots::AI_CONTROL_PLANE_ROOT_TYPES;
pub use roots::ai_control_plane_root_fields;
pub(crate) use roots::is_ai_control_plane_root_field;
