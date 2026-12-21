//! Policy-safe read-only projections of AI sessions, runs, messages,
//! attachments and approvals for host GraphQL schema composition (#184).
//!
//! The persistence records stay crate-private custody records. These
//! projections are separate generated entities over the same AI-owned tables
//! that map only an explicit allowlist of safe columns, generate no
//! mutations or backup descriptors, support opt-in `Changed` delivery, and are
//! decided by [`AiProjectionPolicy`]. Hosts list them in `schema_roots!` and
//! install the policy around their own entity and row policies.

mod admin;
mod companions;
mod entities;
mod policy;

pub use admin::{
    AiAdminProjection, AiAdminProjectionScope, AiBudgetPolicySummaryQueryRoot,
    AiProviderProfileSummaryQueryRoot, AiUsageSummaryQueryRoot,
};
pub use entities::*;
pub use policy::{AiProjectionPolicy, AiProjectionPolicyConfig, AiProjectionPolicyError};

#[cfg(all(test, feature = "sqlite"))]
#[path = "../tests/support/projection_writes.rs"]
mod writes;
