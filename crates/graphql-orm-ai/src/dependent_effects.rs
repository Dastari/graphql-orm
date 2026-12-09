//! AI delete policy for dependent cascade and set-null effects.
//!
//! A generated delete root is classified on its own: the operation's AI
//! execution policy says whether the model may delete that entity. Deleting a
//! row can also delete or rewrite rows of other entities, through declared
//! dependent deletes or physical foreign-key actions. Those rows belong to
//! entities with their own AI policy, which the root's classification says
//! nothing about.
//!
//! [`AiDependentEffectPolicy`] closes that gap for a host that installs it.
//! The host declares, per delete root, the complete set of dependent effects
//! the delete can cause. Before an AI-initiated generated delete is prepared
//! or executed, every declared effect is checked against the dependent
//! entity's own AI policy. A root with no declaration is unproven and is
//! refused.

mod evaluation;
mod policy;
mod types;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) use evaluation::permit_generated_mutation;
pub use policy::AiDependentEffectPolicy;
pub use types::{AiDependentEffect, AiDependentEffectKind, AiDependentEffectRefusal};
