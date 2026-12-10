//! Bounded two-phase cleanup for attachment artifacts and external provider objects.

mod candidates;
mod claim;
mod eligibility;
mod external;
mod finish;

pub(super) use external::ArtifactCleanupOutcome;
