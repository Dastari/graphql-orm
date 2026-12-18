//! Policy-safe read-only projections of AI sessions, runs, messages,
//! attachments and approvals for host GraphQL schema composition (#184).
//!
//! The persistence records stay crate-private custody records. These
//! projections are separate generated entities over the same AI-owned tables
//! that map only an explicit allowlist of safe columns, generate no
//! mutations, no `Changed` subscriptions and no backup descriptors, and are
//! decided by [`AiProjectionPolicy`]. Hosts list them in `schema_roots!` and
//! install the policy around their own entity and row policies.

mod entities;
mod policy;

pub use entities::*;
pub use policy::{AiProjectionPolicy, AiProjectionPolicyConfig, AiProjectionPolicyError};
