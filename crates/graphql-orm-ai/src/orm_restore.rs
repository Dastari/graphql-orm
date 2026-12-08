//! Bounded database-derived restore fact collection.

mod attachment_audit;
mod collector;
mod facts;
mod limits;
mod policy_audit;
mod support;

#[cfg(all(test, feature = "sqlite"))]
mod tests_attachments;
#[cfg(all(test, feature = "sqlite"))]
mod tests_collector;
#[cfg(all(test, feature = "sqlite"))]
mod tests_policies;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub use collector::OrmAiRestoreFactCollector;
pub(crate) use facts::classify_restored_run;
pub use limits::{
    AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits, AiRestorePolicyAuditLimits,
};
